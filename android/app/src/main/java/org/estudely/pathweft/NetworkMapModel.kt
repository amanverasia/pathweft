package org.estudely.pathweft

internal enum class MapMsg {
    INTERNET,
    TITLE, PHONE, CONNECTING, ESTIMATED, TRAY, WRITE, PAGE, SINCE, RANGE, FAR, RELAY_ON, RELAY_OFF, CLOSE,
    SUMMARY, ESTIMATED_CAPTION, RECENTER, CLUSTER,
    SUBTITLE, HALF_NEAR, HALF_INTERNET, CAPTION_INTERNET, LIST_INTERNET, WIFI_NO_ROUTER, WIFI_WITHOUT_ROUTER,
    NOBODY_NEAR_TITLE, NOBODY_NEAR_BODY, NOBODY_NEAR_BODY_BOTH, NOBODY_NEAR_BODY_NOTHING, NOBODY_ADDED_TITLE, NOBODY_ADDED_BODY,
    RELAY_SENTENCE, CLOUD_TITLE, CLOUD_OFF,
    CARD_HOPS, CARD_HOPS_ESTIMATED, CARD_RANGE, CARD_RANGE_ESTIMATED, CARD_FAR, CARD_FAR_ESTIMATED,
    FIRST_STEP, FIRST_STEP_THE, FIRST_STEP_LIST, ALSO_WAY,
    HOPS_VIA, HOPS_VIA_ESTIMATED, RANGE_VIA, RANGE_VIA_ESTIMATED, FAR_VIA, FAR_VIA_ESTIMATED,
    LIST, PICTURE, NOT_IN_REACH, INTERNET_HEADING, NOT_KNOWN_ONLINE, ALSO_INTERNET, INTERNET_CARD, ALSO_INTERNET_CARD,
}

internal enum class MapPlural {
    HOPS, GROUP, PASSED, CLOUD_IN_USE, RELAYS_IN_USE, UNKNOWN_DEVICES,
}

internal interface MapTexts {
    fun text(id: MapMsg, vararg args: Any): String
    fun plural(id: MapPlural, count: Int): String
}

internal enum class MapPlace { DIRECT, BEHIND, INTERNET }

internal data class MapNode(
    val id: String,
    val name: String,
    val detail: String,
    val sector: ConnectionLink? = null,
    val parent: String? = null,
    val contact: String? = null,
    val rings: Int = 0,
    val dashed: Boolean = false,
    val caption: String = "",
    val members: List<MapNode> = emptyList(),
    val waitingCount: Int = 0,
    val alsoInternet: Boolean = false,
    val place: MapPlace = MapPlace.DIRECT,
    val listLines: List<String> = emptyList(),
) {
    val description get() = when {
        id == "internet" -> detail
        members.isNotEmpty() -> listOf(name, members.joinToString(", ") { it.name }).joinToString(". ")
        // The detail says everything the caption says.
        else -> listOf(name, detail).filter { it.isNotBlank() }.joinToString(". ")
    }
}

/** The internet cloud: its words, and whether it is shown dashed and grey (off) or dashed in blue (waiting). */
internal data class MapCloud(
    val title: String,
    val sub: String,
    val off: Boolean,
    val dashed: Boolean,
    val inUse: Int,
)

internal data class MapGraph(
    val me: MapNode,
    val nodes: List<MapNode>,
    val running: Boolean,
    val summary: String,
    val texts: MapTexts,
    val cloud: MapCloud? = null,
    val unknownCount: Int = 0,
    val emptyTitle: String? = null,
    val emptyBody: String? = null,
    val relaySentence: String? = null,
)

internal enum class MapListKind { HEADING, PERSON, TEXT, UNKNOWN, TRAY }
internal enum class MapListSection { NEAR, INTERNET, TRAY, NONE }

internal data class MapListRow(
    val kind: MapListKind,
    val section: MapListSection = MapListSection.NONE,
    val title: String = "",
    val lines: List<String> = emptyList(),
    val node: MapNode? = null,
    val trayPerson: Item.Person? = null,
) {
    /** The row's view is kept by this. A person who moves to the other half gets a new one, with its own circle. */
    val key get() = listOf(kind, section, node?.id ?: trayPerson?.id ?: title.isBlank().takeIf { kind == MapListKind.TEXT }).joinToString(":")
}

internal data class NetworkMapScreen(
    val graph: MapGraph,
    val status: String,
    val tray: List<Item.Person>,
    val addPerson: Boolean,
    val list: List<MapListRow> = emptyList(),
)

internal object NetworkMapModel {
    // The order of the ways, left to right and top to bottom: Bluetooth, the same Wi-Fi, then Wi-Fi without a router.
    private val order = listOf(
        ConnectionLink.BLUETOOTH, ConnectionLink.SAME_WIFI, ConnectionLink.WIFI_AWARE,
        ConnectionLink.WIFI_DIRECT, ConnectionLink.DIRECT_WIFI, ConnectionLink.OTHER, ConnectionLink.FIXED,
    )
    private val noRouter = setOf(ConnectionLink.WIFI_AWARE, ConnectionLink.WIFI_DIRECT, ConnectionLink.DIRECT_WIFI)

    fun build(input: NetworkInput, mapTexts: MapTexts, networkTexts: NetworkTexts): NetworkMapScreen {
        val reply = input.reply.takeIf { input.running }
        val names = input.contacts.orEmpty().associate { it.id to it.name }
        fun name(id: String) = names[id]?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(id)
        val people = NetworkModel.people(input, reply)
        val internet = input.internet
        val reached = people.filter { it.path != null }.associateBy { it.id }
        val clock = NetworkModel.Clock(input.times, reply?.nowMs ?: input.nowMs, networkTexts)
        val status0 = NetworkModel.status(input, reply, people, reached.size, clock, networkTexts).first
        val tray = NetworkModel.awayRows(people.filter { it.path == null && !internet.reaches(it.id) }, ::name,
            reply != null, clock, networkTexts, internet)
        val relay = reply?.relay ?: input.relayOn
        val phone = MapNode("me", mapTexts.text(MapMsg.PHONE), listOfNotNull(status0,
            mapTexts.text(if (relay) MapMsg.RELAY_ON else MapMsg.RELAY_OFF),
            reply?.passedOn?.let { mapTexts.plural(MapPlural.PASSED, it.coerceIn(0, Int.MAX_VALUE.toLong()).toInt()) }
        ).joinToString("\n"))

        val links = reply?.links.orEmpty().associateBy { it.key }
        fun canonical(link: NetworkReply.Link): Long {
            var current = link
            while (true) {
                val next = links[current.same] ?: break
                if (next.key >= current.key || next.over != link.over) break
                current = next
            }
            return current.key
        }
        val groups = links.values.filter { it.neighbour }.sortedBy { it.key }.groupBy(::canonical)
        val roots = linkedMapOf<String, MutableList<NetworkReply.Link>>()
        val owner = mutableMapOf<Long, String>()
        val estimates = mutableSetOf<String>()
        val confirmed = groups.mapValues { (_, group) ->
            group.mapNotNull { it.contact }.distinct().singleOrNull()?.takeIf {
                it in reached && reached[it]?.path?.over != "fixed"
            }
        }
        val confirmedIds = confirmed.values.toSet()
        val claims = reached.values.filter {
            val path = it.path!!
            path.over != "fixed" && path.fewest == 1 && path.most == 1
        }.groupBy { it.path?.link }
        for ((key, group) in groups) {
            val keys = group.map { it.key }.toSet()
            val direct = confirmed[key]
            val estimate = if (group.any { it.contact != null }) null else
                keys.flatMap { claims[it].orEmpty() }.singleOrNull()?.id?.takeUnless { it in confirmedIds }
            if (estimate != null) estimates += estimate
            val id = direct ?: estimate ?: "link:$key"
            roots.getOrPut(id) { mutableListOf() }.addAll(group)
            keys.forEach { owner[it] = id }
        }

        fun transportOf(over: String, transport: String?): String =
            if (connectionLink(over, transport) in noRouter) mapTexts.text(MapMsg.WIFI_NO_ROUTER)
            else NetworkModel.linkText(over, transport, networkTexts)

        fun transportListOf(over: String, transport: String?): String =
            if (connectionLink(over, transport) in noRouter) mapTexts.text(MapMsg.WIFI_WITHOUT_ROUTER)
            else NetworkModel.linkText(over, transport, networkTexts)

        fun mapPathText(path: NetworkReply.Path): String {
            if (path.over == "fixed") return networkTexts.text(Msg.FIXED_ROUTE)
            val parsed = NetworkModel.hops(path)
            if (parsed == null || path.most == null || (parsed.first == 1 && parsed.second > 1)) {
                val base = if ((parsed?.first ?: 0) >= 2) Msg.PATH_THROUGH_OTHERS else Msg.PATH_IN_REACH
                return networkTexts.text(Msg.PATH_WITH_LINK, networkTexts.text(base),
                    transportOf(path.over, path.transport))
            }
            return NetworkModel.pathText(path, networkTexts)
                .replace(NetworkModel.linkText(path.over, path.transport, networkTexts),
                    transportOf(path.over, path.transport))
        }

        fun firstStepLabel(path: NetworkReply.Path, list: Boolean): String {
            val sector = connectionLink(path.over, path.transport)
            val label = if (sector in noRouter) {
                mapTexts.text(if (list) MapMsg.WIFI_WITHOUT_ROUTER else MapMsg.WIFI_NO_ROUTER)
            } else NetworkModel.linkText(path.over, path.transport, networkTexts)
            if (sector != ConnectionLink.SAME_WIFI) return label
            return label.replaceFirstChar { it.lowercase() }
        }

        fun hopsText(path: NetworkReply.Path, parentNameArg: String, estimated: Boolean): Pair<String, String>? {
            val parentName = parentNameArg
            val (low, high) = NetworkModel.hops(path) ?: return null
            if (low == 1 && high > 1) return null
            val via = parentName.isNotEmpty()
            val caption = when {
                low >= 4 && via && estimated -> mapTexts.text(MapMsg.FAR_VIA_ESTIMATED, parentName)
                low >= 4 && via -> mapTexts.text(MapMsg.FAR_VIA, parentName)
                low >= 4 -> mapTexts.text(MapMsg.FAR)
                high > low && via && estimated -> mapTexts.text(MapMsg.RANGE_VIA_ESTIMATED, low, high, parentName)
                high > low && via -> mapTexts.text(MapMsg.RANGE_VIA, low, high, parentName)
                high > low -> mapTexts.text(MapMsg.RANGE, low, high)
                via && estimated -> mapTexts.text(MapMsg.HOPS_VIA_ESTIMATED, low, parentName)
                via -> mapTexts.text(MapMsg.HOPS_VIA, low, parentName)
                else -> mapTexts.plural(MapPlural.HOPS, low)
            }
            val card = when {
                !via -> caption
                low >= 4 && estimated -> mapTexts.text(MapMsg.CARD_FAR_ESTIMATED, parentName)
                low >= 4 -> mapTexts.text(MapMsg.CARD_FAR, parentName)
                high > low && estimated -> mapTexts.text(MapMsg.CARD_RANGE_ESTIMATED, low, high, parentName)
                high > low -> mapTexts.text(MapMsg.CARD_RANGE, low, high, parentName)
                estimated -> mapTexts.text(MapMsg.CARD_HOPS_ESTIMATED, low, parentName)
                else -> mapTexts.text(MapMsg.CARD_HOPS, low, parentName)
            }
            return caption to card
        }

        fun contact(person: NetworkReply.Person): MapNode {
            val answered = person.path!!
            val fixed = answered.over == "fixed"
            val group = roots[person.id].orEmpty()
            // The path of the answer can run over somebody else's device although this person's own is linked: then
            // their own link counts, and nothing else of that path.
            val path = when {
                fixed || group.isEmpty() || group.any { it.key == answered.link } -> answered
                else -> group.first().let { NetworkReply.Path(it.over, 1, 1, it.transport, it.key) }
            }
            // A person with a linked device of their own is reached directly, never behind
            // someone else — even when the path in the answer runs over another device. This
            // also breaks pairs pointing at each other: each has its own link, so both are direct.
            val ownRoot = group.isNotEmpty()
            val rootId = if (fixed) null else owner[path.link]
            val rawParentId = rootId?.takeIf { it != person.id && it in reached }
            val parentId = if (ownRoot) null else rawParentId
            // Behind a linked device of somebody we do not know.
            val behindUnknown = parentId == null && !ownRoot && rootId?.startsWith("link:") == true
            val behind = parentId != null || behindUnknown
            val parentName = parentId?.let { name(it) }
            val estimatedParent = parentId != null && parentId in estimates
            val isEstimatedRoot = group.isNotEmpty() && person.id in estimates
            // Sign, caption and list name the way of this person's own path (its own link),
            // not the lowest link key of the group. Other ways the person is also linked are
            // named as "also …" in the card and the list.
            val ownLink = path.link?.let { links[it] }
            val ownOver = ownLink?.over ?: path.over
            val ownTransport = ownLink?.transport ?: path.transport
            val ownSector = connectionLink(ownOver, ownTransport)
            val ownCaption = transportOf(ownOver, ownTransport)
            val ownList = transportListOf(ownOver, ownTransport)
            val captionLabels = group.map { transportOf(it.over, it.transport) }.distinct()
            val listLabels = group.map { transportListOf(it.over, it.transport) }.distinct()
            val sector = ownSector
            val hops = hopsText(path, parentName.orEmpty(), estimatedParent)
            val caption = when {
                fixed -> networkTexts.text(Msg.FIXED_ROUTE)
                parentId != null -> hops?.first ?: networkTexts.text(Msg.PATH_IN_REACH)
                behindUnknown -> hops?.first ?: networkTexts.text(Msg.PATH_IN_REACH)
                isEstimatedRoot -> mapTexts.text(MapMsg.ESTIMATED_CAPTION, ownCaption)
                hops != null && (NetworkModel.hops(path)?.first ?: 1) > 1 -> hops.first
                else -> ownCaption
            }
            val also = internet.reaches(person.id)
            val waitingLine = person.waiting.takeIf { it > 0 }
                ?.let { networkTexts.plural(Plural.MESSAGES_WAITING, it, it) }
            val tail = listOfNotNull(
                path.sinceMs?.let { mapTexts.text(MapMsg.SINCE, clock.whenReached(it)) },
                person.reachedMs?.let { networkTexts.text(Msg.LAST_REACHED, clock.whenReached(it)) },
                waitingLine,
            )
            val alsoCaption = captionLabels.filter { it != ownCaption }
            val alsoList = listLabels.filter { it != ownList }
            val head = when {
                fixed -> listOf(networkTexts.text(Msg.FIXED_ROUTE))
                parentId != null && hops != null -> listOf(hops.second,
                    if (connectionLink(path.over, path.transport) == ConnectionLink.SAME_WIFI)
                        mapTexts.text(MapMsg.FIRST_STEP_THE, firstStepLabel(path, false), parentName.orEmpty(), name(person.id))
                    else mapTexts.text(MapMsg.FIRST_STEP, firstStepLabel(path, false), parentName.orEmpty(), name(person.id)))
                else -> listOf(mapPathText(path))
            }
            val detail = (head + listOfNotNull(
                if (person.id in estimates && parentId == null) mapTexts.text(MapMsg.ESTIMATED) else null,
                if (alsoCaption.isNotEmpty()) mapTexts.text(MapMsg.ALSO_WAY, alsoCaption.joinToString(", ")) else null,
            ) + tail + listOfNotNull(
                if (also) mapTexts.text(MapMsg.ALSO_INTERNET_CARD, name(person.id)) else null,
            )).joinToString("\n")
            val listLines = when {
                fixed -> listOf(caption) + listOfNotNull(waitingLine)
                behind -> listOf(
                    caption + if (also) " · " + mapTexts.text(MapMsg.ALSO_INTERNET) else "",
                    mapTexts.text(MapMsg.FIRST_STEP_LIST, firstStepLabel(path, true)),
                ) + listOfNotNull(waitingLine)
                else -> {
                    val lowHigh = NetworkModel.hops(path)
                    val summary = when {
                        isEstimatedRoot -> mapTexts.text(MapMsg.ESTIMATED)
                        lowHigh == null -> networkTexts.text(Msg.PATH_IN_REACH)
                        lowHigh.first == 1 && lowHigh.second == 1 -> networkTexts.text(Msg.PATH_DIRECT)
                        else -> hopsText(path, "", estimatedParent)?.first ?: networkTexts.text(Msg.PATH_IN_REACH)
                    }
                    listOf(
                        ownList,
                        summary + if (also) " · " + mapTexts.text(MapMsg.ALSO_INTERNET) else "",
                    ) + listOfNotNull(
                        if (alsoList.isNotEmpty()) mapTexts.text(MapMsg.ALSO_WAY, alsoList.joinToString(", ")) else null,
                        waitingLine,
                    )
                }
            }
            val totalRings = NetworkModel.rings(path)
            val estimatedAny = person.id in estimates || (parentId != null && parentId in estimates)
            return MapNode(person.id, name(person.id), detail, sector, parentId, person.id,
                rings = when {
                    fixed || group.isNotEmpty() -> 0
                    parentId != null -> (totalRings - 1).coerceAtLeast(0)
                    else -> totalRings
                },
                dashed = !fixed && (estimatedAny || (group.isEmpty() &&
                    (NetworkModel.hops(path) == null || path.most == null ||
                        (NetworkModel.hops(path)?.second ?: 1) > (NetworkModel.hops(path)?.first ?: 1)))),
                caption = caption, waitingCount = person.waiting.coerceAtLeast(0), alsoInternet = also,
                place = if (behind) MapPlace.BEHIND else MapPlace.DIRECT, listLines = listLines)
        }

        val nearAll = if (input.running) reached.values.map { contact(it) } else emptyList()
        val direct = nearAll.filter { it.place == MapPlace.DIRECT }.sortedWith(
            compareBy({ order.indexOf(it.sector) }, { it.name.lowercase() }, { it.id }))
        val directIndex = direct.mapIndexed { index, node -> node.id to index }.toMap()
        val behind = nearAll.filter { it.place == MapPlace.BEHIND }.sortedWith(
            compareBy({ directIndex[it.parent] ?: Int.MAX_VALUE },
                { reached[it.id]?.path?.fewest ?: Int.MAX_VALUE }, { it.name.lowercase() }, { it.id }))
        val nearOrdered = direct + behind
        // Every linked device of nobody we know, also one that leads to someone; not one that is probably a contact's.
        val unknownCount = if (input.running) groups.count { (key, group) ->
            group.all { it.contact == null } && "link:$key" in roots } else 0

        val internetOrdered = if (input.running) {
            people.filter { it.path == null && internet.reaches(it.id) }
                .sortedWith(compareBy({ name(it.id).lowercase() }, { it.id }))
                .map { person ->
                    val tail = listOfNotNull(
                        person.reachedMs?.let { networkTexts.text(Msg.LAST_REACHED, clock.whenReached(it)) },
                        person.waiting.takeIf { it > 0 }?.let {
                            networkTexts.plural(Plural.MESSAGES_WAITING, it, it)
                        },
                    )
                    MapNode(person.id, name(person.id),
                        (listOf(mapTexts.text(MapMsg.INTERNET_CARD, name(person.id))) + tail).joinToString("\n"),
                        contact = person.id,
                        caption = mapTexts.text(MapMsg.CAPTION_INTERNET),
                        waitingCount = person.waiting.coerceAtLeast(0), place = MapPlace.INTERNET,
                        listLines = listOf(mapTexts.text(MapMsg.LIST_INTERNET),
                            if (person.waiting > 0) networkTexts.plural(Plural.MESSAGES_WAITING, person.waiting, person.waiting)
                            else mapTexts.text(MapMsg.NOT_KNOWN_ONLINE)))
                }
        } else emptyList()

        val cloud = if (!input.running) null else {
            val inUse = internet.relays.count { it.optBoolean("in_use") }
            when {
                !internet.enabled || internet.state == "off" -> MapCloud(
                    mapTexts.text(MapMsg.CLOUD_OFF), "", off = true, dashed = true, inUse = inUse)
                internet.state == "on" && internet.label == null -> MapCloud(
                    mapTexts.text(MapMsg.CLOUD_TITLE), mapTexts.plural(MapPlural.CLOUD_IN_USE, inUse),
                    off = false, dashed = false, inUse = inUse)
                else -> MapCloud(mapTexts.text(MapMsg.CLOUD_TITLE), input.internetText,
                    off = false, dashed = true, inUse = inUse)
            }
        }
        val cloudNode = cloud?.let {
            MapNode(ConnectionLink.INTERNET.key, mapTexts.text(MapMsg.INTERNET),
                if (it.off) it.title else it.sub,
                dashed = it.dashed)
        }

        val addPerson = input.contacts?.isEmpty() == true && reached.isEmpty() && people.isEmpty()
        val nobodyNearBody = if (input.running && reply != null && nearOrdered.isEmpty() && !addPerson && input.contacts != null) {
            val bt = input.bluetooth
            val btLooking = bt.adapter == BluetoothInput.Adapter.ON && bt.listening && !bt.missingPermission
            val wa = input.wifiAware
            val wd = input.wifiDirect
            val wifiLooking = input.lan.on ||
                (wa.active && wa.error.isNullOrEmpty()) ||
                (wd.active && wd.error.isNullOrEmpty() && !wd.blocked)
            when {
                btLooking && wifiLooking -> mapTexts.text(MapMsg.NOBODY_NEAR_BODY_BOTH,
                    networkTexts.text(Msg.LINK_BLUETOOTH), networkTexts.text(Msg.WIFI))
                btLooking -> mapTexts.text(MapMsg.NOBODY_NEAR_BODY, networkTexts.text(Msg.LINK_BLUETOOTH))
                wifiLooking -> mapTexts.text(MapMsg.NOBODY_NEAR_BODY, networkTexts.text(Msg.WIFI))
                else -> mapTexts.text(MapMsg.NOBODY_NEAR_BODY_NOTHING)
            }
        } else null
        val emptyTitle = when {
            !input.running -> null
            addPerson -> mapTexts.text(MapMsg.NOBODY_ADDED_TITLE)
            nobodyNearBody != null -> mapTexts.text(MapMsg.NOBODY_NEAR_TITLE)
            else -> null
        }
        val emptyBody = when {
            !input.running -> null
            addPerson -> mapTexts.text(MapMsg.NOBODY_ADDED_BODY)
            else -> nobodyNearBody
        }
        val relaySentence = if (input.running && nearOrdered.isEmpty() && internetOrdered.isNotEmpty())
            mapTexts.text(MapMsg.RELAY_SENTENCE) else null

        val subtitle = when {
            !input.running -> status0
            // Said here and not above the map, which would change its height.
            reply == null && !addPerson -> mapTexts.text(MapMsg.CONNECTING)
            input.contacts.isNullOrEmpty() -> status0
            else -> mapTexts.text(MapMsg.SUBTITLE, nearOrdered.size, internetOrdered.size)
        }

        val rows = mutableListOf<MapListRow>()
        if (input.running && addPerson) {
            rows += MapListRow(MapListKind.HEADING, MapListSection.NONE, emptyTitle.orEmpty())
            rows += MapListRow(MapListKind.TEXT, MapListSection.NONE, lines = listOf(emptyBody.orEmpty()))
        } else {
            rows += MapListRow(MapListKind.HEADING, MapListSection.NEAR, mapTexts.text(MapMsg.HALF_NEAR))
            if (input.running) {
                rows += MapListRow(MapListKind.PERSON, MapListSection.NEAR, phone.name,
                    phone.detail.lines(), phone)
            }
            if (nobodyNearBody != null) {
                rows += MapListRow(MapListKind.TEXT, MapListSection.NEAR,
                    title = mapTexts.text(MapMsg.NOBODY_NEAR_TITLE), lines = listOf(nobodyNearBody))
            }
            for (node in nearOrdered) {
                rows += MapListRow(MapListKind.PERSON, MapListSection.NEAR, node.name, node.listLines, node)
            }
            if (unknownCount > 0) {
                rows += MapListRow(MapListKind.UNKNOWN, MapListSection.NEAR,
                    mapTexts.plural(MapPlural.UNKNOWN_DEVICES, unknownCount))
            }
            if (!input.running) {
                rows += MapListRow(MapListKind.TEXT, MapListSection.NEAR, lines = listOf(status0))
            }
            if (internetOrdered.isNotEmpty()) {
                val headingArg = if (cloud?.dashed == true && cloud.sub.isNotBlank()) cloud.sub
                    else mapTexts.plural(MapPlural.RELAYS_IN_USE, cloud?.inUse ?: 0)
                rows += MapListRow(MapListKind.HEADING, MapListSection.INTERNET,
                    mapTexts.text(MapMsg.INTERNET_HEADING, headingArg))
                for (node in internetOrdered) {
                    rows += MapListRow(MapListKind.PERSON, MapListSection.INTERNET, node.name, node.listLines, node)
                }
                relaySentence?.let {
                    rows += MapListRow(MapListKind.TEXT, MapListSection.INTERNET, lines = listOf(it))
                }
            } else if (input.running && cloud != null) {
                rows += MapListRow(MapListKind.HEADING, MapListSection.INTERNET,
                    mapTexts.text(MapMsg.HALF_INTERNET))
                rows += MapListRow(MapListKind.TEXT, MapListSection.INTERNET, title = cloud.title,
                    lines = listOfNotNull(cloud.sub.takeIf { it.isNotBlank() }))
            }
        }
        if (tray.isNotEmpty()) {
            rows += MapListRow(MapListKind.HEADING, MapListSection.TRAY, mapTexts.text(MapMsg.NOT_IN_REACH))
            for (person in tray) {
                rows += MapListRow(MapListKind.TRAY, MapListSection.TRAY, person.name,
                    listOfNotNull(person.looking, person.text, person.waiting), trayPerson = person)
            }
        }

        val graph = MapGraph(phone, nearOrdered + internetOrdered + listOfNotNull(cloudNode),
            input.running, mapTexts.text(MapMsg.SUMMARY, mapTexts.text(MapMsg.TITLE), subtitle), mapTexts,
            cloud = cloud, unknownCount = unknownCount, emptyTitle = emptyTitle, emptyBody = emptyBody,
            relaySentence = relaySentence)
        return NetworkMapScreen(graph, subtitle, tray, addPerson, rows)
    }

    /** Opened anew, the list comes first for TalkBack, for large text, and on a low screen, where the picture shows no names. */
    fun startsWithList(talkBack: Boolean, fontScale: Float, screenHeightDp: Int) =
        talkBack || fontScale >= 1.5f || screenHeightDp < 480

    /**
     * The person, this phone, cloud or +N with this [id] in a new answer. A +N lives only in the picture, so it is
     * known by its [members]: it stays while any of them is there.
     */
    fun find(graph: MapGraph, id: String, members: List<String> = emptyList()): MapNode? {
        if (members.isEmpty()) return (graph.nodes + graph.me).find { it.id == id }
        val still = members.mapNotNull { member -> graph.nodes.find { it.id == member } }
        return if (still.isEmpty()) null else NetworkMapLayout.cluster(id, still, graph.texts)
    }
}
