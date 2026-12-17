package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import java.time.Instant
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/*
 * What the Apps place and the page of one app show (D-56), worked out from the app registry, the names Android gives
 * the apps, the owner's people and what the node keeps for each app. No Android types: the screens only draw the
 * result, and JVM tests check every state. Nothing here changes what an app is allowed: that stays with
 * [AppAccessRegistry], and the screens call it only when the owner taps.
 */

/** One of the owner's people, as the Apps screens need them. */
internal data class AppsPerson(val id: String, val name: String?, val blocked: Boolean)

/** A group the node keeps, with the app channel signed into it when it was made: that never changes. */
internal data class AppsGroup(
    val id: String, val name: String?, val channel: String, val ownerIsMember: Boolean, val keyChangesPending: Int,
)

/** What the node keeps for the apps, read while the network runs. A part that is null was not read (yet). */
internal data class AppsNode(
    val shares: List<AppInboxUse.Share>? = null,
    val limits: AppInboxUse.Limits? = null,
    /** The sends of each app that still wait to go out, by channel. */
    val waiting: Map<String, Int>? = null,
    val groups: List<AppsGroup>? = null,
)

internal data class AppsInput(
    /** Null when the registry could not be read; [grantsError] says why. */
    val grants: List<AppGrant>?,
    val grantsError: String? = null,
    /** The names Android gives the apps it can see, by package. The others are shown by their package name. */
    val labels: Map<String, String> = emptyMap(),
    /** The owner's people. Null until they were read. */
    val people: List<AppsPerson>? = null,
    val running: Boolean,
    val node: AppsNode = AppsNode(),
    val nowMs: Long,
    val times: NetworkTimes,
    /** Why a saved contact cannot be used (the bridge refuses it, for example an old key), or null. */
    val peopleProblem: String? = null,
)

/** The owner answers that the Apps screens read, taken apart without Android. A row that cannot be read is left out. */
internal object AppsReplies {
    private fun text(row: JSONObject, key: String): String? =
        if (row.isNull(key)) null else row.optString(key, "").takeIf { it.isNotEmpty() }

    /**
     * The owner's people from the `result` of the bridge's `contact_ids` (one row per saved key, with its node ID or why
     * the bridge refuses it), the names the owner gave them by key, and the blocked node IDs. The first refusal comes
     * with them: such a contact cannot be chosen, and the page says why.
     */
    fun people(contactIds: JSONObject, names: Map<String, String>, blocked: Set<String>): Pair<List<AppsPerson>, String?> {
        val rows = contactIds.optJSONArray("contacts") ?: JSONArray()
        val split = ContactChoices.split((0 until rows.length()).mapNotNull { rows.optJSONObject(it) }.map {
            ContactChoices.Entry(it.optString("key"), text(it, "id"), text(it, "error"))
        })
        val people = split.usable.distinctBy { it.id }.map { AppsPerson(it.id!!, names[it.key]?.takeIf(String::isNotBlank), it.id in blocked) }
        return people to split.problem
    }

    /** The groups in the rows of `group_list` (every page joined). */
    fun groupIds(list: JSONObject): List<String> {
        val rows = list.optJSONArray("groups") ?: return emptyList()
        return (0 until rows.length()).mapNotNull { rows.optJSONObject(it)?.let { row -> text(row, "group") } }
            .filter(AppAccessProtocol::isValidNodeId)
    }

    /**
     * The groups of `group_list`, each with the app channel that its `group show` named ([channels], by group). A group
     * whose channel is not known is left out: it cannot be said whose it is.
     */
    fun groups(list: JSONObject, channels: Map<String, String>): List<AppsGroup> {
        val rows = list.optJSONArray("groups") ?: return emptyList()
        return (0 until rows.length()).mapNotNull { rows.optJSONObject(it) }.mapNotNull { row ->
            val id = text(row, "group")?.takeIf(AppAccessProtocol::isValidNodeId) ?: return@mapNotNull null
            val channel = channels[id] ?: return@mapNotNull null
            AppsGroup(id, text(row, "name"), channel, row.optBoolean("owner_is_member"), row.optInt("key_changes_pending"))
        }
    }

    /** The channel signed into a group, from the first page of its `group show`. */
    fun channel(show: JSONObject): String? = text(show, "channel")

    /** How many sends of each app still wait to go out (queued, on their way or not confirmed), from the owner's `outbox`. */
    fun waiting(outbox: JSONObject): Map<String, Int> {
        val rows = outbox.optJSONArray("entries") ?: return emptyMap()
        return (0 until rows.length()).mapNotNull { rows.optJSONObject(it) }
            .filter { text(it, "state") in WAITING_STATES }
            .mapNotNull { text(it, "channel") }
            .groupingBy { it }.eachCount()
    }

    private val WAITING_STATES = setOf("queued", "in_flight", "unconfirmed")
}

/**
 * Where an app stands. The built-in chat is one of the allowed apps and cannot be removed. [CHANGED] is a page whose
 * request was replaced, by another installation with the same name, after the page was drawn: it decides nothing.
 */
internal enum class AppsKind { ASKING, BUILT_IN, ALLOWED, NO_ACCESS, CHANGED }

internal sealed interface AppsItem {
    val key: String

    data class Intro(override val key: String, val text: String) : AppsItem
    data class Heading(override val key: String, val text: String, val divider: Boolean) : AppsItem
    /**
     * [face] is the letter on the app's square; null for the built-in chat, which shows its icon. [packageLine] is the
     * app's package, on a line of its own below the name, when the name alone does not say which app it is.
     */
    data class App(
        override val key: String, val channel: String, val kind: AppsKind, val face: String?, val title: String,
        val text: String, val side: String?, val sideTone: Tone, val review: String?, val description: String,
        val reviewDescription: String?, val packageLine: String? = null,
    ) : AppsItem
    /** [small] is a line of figures in a smaller size, under the apps it is about. */
    data class Note(override val key: String, val text: String, val tone: Tone, val small: Boolean = false) : AppsItem
}

/** The Apps place: its rows, and how many apps ask for access (the badge). */
internal data class AppsList(val items: List<AppsItem>, val asking: Int)

internal enum class AppsPageAction { REFUSE, ALLOW, UNDO, SAVE }

/** The page of one app. Each part is null when it has nothing to say for this app. */
internal data class AppsPage(
    val kind: AppsKind?,
    val channel: String,
    val title: String,
    val intro: String,
    val origin: String?,
    val people: People?,
    val groupsSwitch: Setting?,
    val groups: Groups?,
    val messages: Messages?,
    val end: String?,
    val footnote: String?,
    val buttons: List<Button>,
) {
    /** [problem] says why a saved contact cannot be chosen; it is said in the colour that needs the owner. */
    data class People(val title: String, val text: String, val picks: List<Pick>, val note: String?, val problem: String?)
    /** [state] is what TalkBack says for the box: chosen or not. */
    data class Pick(val id: String, val name: String, val text: String?, val checked: Boolean, val description: String, val state: String)
    data class Setting(val title: String, val text: String, val on: Boolean, val description: String)
    data class Groups(val title: String?, val rows: List<GroupLine>, val note: String?)
    data class GroupLine(val id: String, val name: String, val text: String, val attention: String?, val description: String)
    /** [attention] is said in the colour that needs the owner: the share is full. */
    data class Messages(val title: String, val text: String, val attention: String?, val delete: String?, val count: Int)
    data class Button(val label: String, val action: AppsPageAction, val go: Boolean)
}

/** Every text of the two screens. The Android side reads them from `res/values/apps.xml`. */
internal enum class AppsMsg {
    TITLE, INTRO, ASKING_TITLE, ALLOWED_TITLE, NO_ACCESS_TITLE, NOBODY_YET, NOBODY, REVIEW, REVIEW_DESCRIPTION,
    ASKS_DESCRIPTION, NO_ACCESS_DESCRIPTION, CHAT, BUILT_IN, BUILT_IN_WITH, NAMES_MORE, NAME_WITH_ID, KEPT_SIDE,
    NO_OTHER_APPS, STOPPED_NOTE, FULL, LIST_ERROR,
    BACK, PAGE_ASKS, PAGE_ALLOWED, PAGE_NO_ACCESS, PAGE_GONE, PAGE_CHAT_KEPT, CHANGED, ORIGIN_INSTALLED, REACH_TITLE,
    REACH_TEXT, REACH_NOBODY_ADDED, REACH_READING, PEOPLE_PROBLEM, PERSON_BLOCKED, PERSON_GONE, PERSON_CHOSEN,
    PERSON_NOT_CHOSEN, LIMIT, GROUPS_TITLE, GROUPS_TEXT, GROUPS_LIST_TITLE, GROUPS_STOPPED, GROUP_MEMBER, GROUP_NOT_MEMBER,
    GROUP_NO_NAME, MESSAGES_TITLE, MESSAGES_USE, MESSAGES_NONE, MESSAGES_FULL, MESSAGES_STOPPED, DELETE_MESSAGES,
    DELETE_MESSAGES_TITLE, DELETE, END, END_TITLE, END_TEXT, FOOTNOTE, REFUSE, ALLOW, UNDO, SAVE, KIB, BUSY,
}

/** The texts that have a number in them: the form follows the number. */
internal enum class AppsPlural {
    PEOPLE, GROUPS, MESSAGES_KEPT, ALLOW_FOR, SAVE_FOR, WAITING, EXPIRED, KEY_CHANGES, DELETE_MESSAGES_TEXT, SPACE,
}

internal interface AppsTexts {
    fun text(id: AppsMsg, vararg args: Any): String
    fun plural(id: AppsPlural, count: Int, vararg args: Any): String
}

internal object AppsModel {
    /** An app may be allowed to reach this many people (D-17). */
    const val MOST_PEOPLE = AppAccessRegistry.MAX_CONTACTS
    /** So many names are written out in an app's row; the rest are counted. */
    private const val NAMES_SHOWN = 3
    /** Android lets an app choose any name; a longer one is cut here. */
    private const val LABEL_CAP = 40
    private val CHAT = AppAccessProtocol.CHAT_CHANNEL

    // The Apps place.

    fun list(input: AppsInput, texts: AppsTexts): AppsList {
        val grants = input.grants.orEmpty()
        val asking = grants.filter { it.contacts == null }
        val allowed = grants.filter { it.contacts != null }
        val leftovers = leftovers(input)
        // An app may give itself any name, also the name of another app. Two that look alike are told apart by package.
        val titles = (grants.map { it.caller.packageName } + leftovers).associateWith { title(it, input) }
        val counts = (titles.values + texts.text(AppsMsg.CHAT)).groupingBy { it.lowercase() }.eachCount()
        fun packageLine(channel: String): String? = channel.takeIf { counts.getValue(titles.getValue(channel).lowercase()) > 1 }

        val items = mutableListOf<AppsItem>(AppsItem.Intro("intro", texts.text(AppsMsg.INTRO)))
        if (input.grants == null) {
            items += AppsItem.Note("error", texts.text(AppsMsg.LIST_ERROR, input.grantsError.orEmpty()).trim(), Tone.ATTENTION)
        }
        var first = true
        fun heading(key: String, text: AppsMsg) {
            items += AppsItem.Heading(key, texts.text(text), divider = !first)
            first = false
        }
        if (asking.isNotEmpty()) {
            heading("asking", AppsMsg.ASKING_TITLE)
            for (grant in asking.sortedWith(byTitle(titles) { it.caller.packageName })) {
                val channel = grant.caller.packageName
                val title = titles.getValue(channel)
                // The name is the app's own choice; the package says which app asks, before anyone taps Review.
                val text = texts.text(AppsMsg.NOBODY_YET)
                items += AppsItem.App("app:$channel", channel, AppsKind.ASKING, face(title), title, text, null,
                    Tone.NORMAL, texts.text(AppsMsg.REVIEW), describe(texts.text(AppsMsg.ASKS_DESCRIPTION, title), channel, text),
                    texts.text(AppsMsg.REVIEW_DESCRIPTION, title), packageLine = channel)
            }
        }
        heading("allowed", AppsMsg.ALLOWED_TITLE)
        items += chatRow(input, texts)
        for (grant in allowed.sortedWith(byTitle(titles) { it.caller.packageName })) {
            val channel = grant.caller.packageName
            val title = titles.getValue(channel)
            val text = reach(grant.contacts.orEmpty(), input, texts)
            val (side, tone) = keptSide(channel, input, texts)
            val line = packageLine(channel)
            items += AppsItem.App("app:$channel", channel, AppsKind.ALLOWED, face(title), title, text, side, tone, null,
                describe(title, line, text, side?.replace("\n", " ")), null, line)
        }
        if (grants.isEmpty() && leftovers.isEmpty() && input.grants != null) {
            items += AppsItem.Note("no-other-apps", texts.text(AppsMsg.NO_OTHER_APPS), Tone.NORMAL)
        }
        // What all apps together keep: small under the allowed apps, in the colour that needs the owner when it is full.
        val limits = input.node.limits
        if (input.running && limits != null) items += if (limits.appsFull) AppsItem.Note("space", texts.text(AppsMsg.FULL), Tone.ATTENTION)
            else AppsItem.Note("space", texts.plural(AppsPlural.SPACE, limits.placesLeft, limits.placesLeft, kib(limits.appBytes, texts),
                kib(limits.totalBytes, texts)), Tone.NORMAL, small = true)
        if (leftovers.isNotEmpty()) {
            heading("no-access", AppsMsg.NO_ACCESS_TITLE)
            for (channel in leftovers.sortedWith(byTitle(titles) { it })) {
                val title = titles.getValue(channel)
                val text = kept(channel, input, texts)
                val line = packageLine(channel)
                items += AppsItem.App("kept:$channel", channel, AppsKind.NO_ACCESS, face(title), title, text, null, Tone.NORMAL,
                    null, describe(texts.text(AppsMsg.NO_ACCESS_DESCRIPTION, title), line, text), null, line)
            }
        }
        if (!input.running) items += AppsItem.Note("stopped", texts.text(AppsMsg.STOPPED_NOTE), Tone.NORMAL)
        return AppsList(items, asking.size)
    }

    private fun chatRow(input: AppsInput, texts: AppsTexts): AppsItem.App {
        val people = input.people?.count { !it.blocked }?.takeIf { it > 0 }
        // The chat shows a group in Chats while this phone is a member of it, and so does this count.
        val groups = input.node.groups?.count { it.channel == CHAT && it.ownerIsMember }?.takeIf { it > 0 && input.running }
        val parts = listOfNotNull(people?.let { texts.plural(AppsPlural.PEOPLE, it, it) },
            groups?.let { texts.plural(AppsPlural.GROUPS, it, it) })
        val text = if (parts.isEmpty()) texts.text(AppsMsg.BUILT_IN) else texts.text(AppsMsg.BUILT_IN_WITH, parts.joinToString(", "))
        val title = texts.text(AppsMsg.CHAT)
        return AppsItem.App("chat", CHAT, AppsKind.BUILT_IN, null, title, text, null, Tone.NORMAL, null, describe(title, text), null)
    }

    /**
     * Apps without access for which the node still keeps messages or groups: revoked, uninstalled or never allowed, and
     * messages that came for the built-in chat's name as for an app (its groups are in Chats). None while the registry
     * cannot be read: an allowed app would be listed here.
     */
    private fun leftovers(input: AppsInput): Set<String> {
        if (!input.running || input.grants == null) return emptySet()
        val known = input.grants.map { it.caller.packageName }.toSet()
        val withMessages = input.node.shares.orEmpty().filter { it.messages > 0 }.map { it.channel }
        val withGroups = input.node.groups.orEmpty().map { it.channel }.filter { it != CHAT }
        return (withMessages + withGroups).filter { it !in known }.toSortedSet()
    }

    /** People whose names look the same, ignoring case: each of them is shown with the start of their ID. */
    private fun twins(people: List<AppsPerson>?): Set<String> =
        people.orEmpty().groupBy { name(it).lowercase() }.values.filter { it.size > 1 }.flatten().map { it.id }.toSet()

    /** Whom an allowed app reaches: the people it was given who are still the owner's and not blocked. */
    private fun reach(contacts: List<String>, input: AppsInput, texts: AppsTexts): String {
        val people = input.people ?: return if (contacts.isEmpty()) texts.text(AppsMsg.NOBODY)
            else texts.plural(AppsPlural.PEOPLE, contacts.size, contacts.size)
        val byId = people.associateBy { it.id }
        val twins = twins(people)
        val names = contacts.mapNotNull { byId[it]?.takeIf { person -> !person.blocked } }
            .map { if (it.id in twins) texts.text(AppsMsg.NAME_WITH_ID, name(it), SavedMessages.shortId(it.id)) else name(it) }
            .sortedWith(compareBy({ it.lowercase() }, { it }))
        return when {
            names.isEmpty() -> texts.text(AppsMsg.NOBODY)
            names.size <= NAMES_SHOWN -> names.joinToString(", ")
            else -> texts.text(AppsMsg.NAMES_MORE, names.take(NAMES_SHOWN).joinToString(", "), names.size - NAMES_SHOWN)
        }
    }

    private fun share(channel: String, input: AppsInput) =
        input.node.shares?.firstOrNull { it.channel == channel }.takeIf { input.running }

    private fun shareLimit(input: AppsInput) = input.node.limits?.shareMessages ?: DEFAULT_SHARE

    /** "3 of 16 messages kept" at the end of an allowed app's row, while there are any. */
    private fun keptSide(channel: String, input: AppsInput, texts: AppsTexts): Pair<String?, Tone> {
        val share = share(channel, input)?.takeIf { it.messages > 0 } ?: return null to Tone.NORMAL
        return texts.text(AppsMsg.KEPT_SIDE, share.messages, shareLimit(input)) to if (share.full) Tone.ATTENTION else Tone.NORMAL
    }

    /** What is still kept for an app without access. */
    private fun kept(channel: String, input: AppsInput, texts: AppsTexts): String {
        val messages = share(channel, input)?.messages ?: 0
        val groups = if (channel == CHAT) 0 else groupsOf(channel, input)?.size ?: 0
        return listOfNotNull(messages.takeIf { it > 0 }?.let { texts.plural(AppsPlural.MESSAGES_KEPT, it, it) },
            groups.takeIf { it > 0 }?.let { texts.plural(AppsPlural.GROUPS, it, it) }).joinToString(", ")
    }

    // The page of one app.

    /** The people the app may reach as saved; an app that asks has none yet. */
    fun saved(channel: String, input: AppsInput): Set<String> =
        input.grants?.firstOrNull { it.caller.packageName == channel }?.contacts?.toSet().orEmpty()

    /** The choice with [id] changed, or null when it would be one person more than an app may reach. */
    fun toggle(current: Set<String>, id: String): Set<String>? = when {
        id in current -> current - id
        current.size >= MOST_PEOPLE -> null
        else -> current + id
    }

    /** The installation a page was drawn for, as text for the page's saved state. */
    fun callerState(caller: AppCaller): String = JSONObject().put("package", caller.packageName)
        .put("signers", JSONArray(caller.signers)).put("installed_at", caller.installedAt).toString()

    /** The installation of [callerState], or null for anything else. */
    fun callerFrom(state: String?): AppCaller? = try {
        val json = JSONObject(requireNotNull(state))
        val signers = json.getJSONArray("signers")
        AppCaller(json.getString("package"), List(signers.length(), signers::getString), json.getLong("installed_at"))
    } catch (_: Exception) {
        null
    }

    /**
     * The page of the app with package [channel]. [chosen] is the owner's choice of people while it is not saved yet,
     * and [groupsWanted] the Groups switch of an app that asks: both are kept by the screen until the owner decides.
     * [drawnFor] is the installation the page was first drawn for: when the registry now holds another one, the page
     * decides nothing for it, and the owner's choices made for the first one are not shown for the second.
     */
    fun page(
        channel: String, input: AppsInput, chosen: Set<String>?, groupsWanted: Boolean, drawnFor: AppCaller?, texts: AppsTexts,
    ): AppsPage {
        if (channel == CHAT) return chatKept(input, texts)
        val title = title(channel, input)
        if (input.grants == null) {
            return AppsPage(null, channel, title, texts.text(AppsMsg.LIST_ERROR, input.grantsError.orEmpty()).trim(), channel,
                null, null, null, null, null, null, emptyList())
        }
        val grant = input.grants.firstOrNull { it.caller.packageName == channel }
        if (grant != null && drawnFor != null && grant.caller != drawnFor) {
            return AppsPage(AppsKind.CHANGED, channel, title, texts.text(AppsMsg.CHANGED), null, null, null, null, null, null,
                null, emptyList())
        }
        val saved = saved(channel, input)
        val choice = chosen ?: saved
        val clock = Dates(input)
        val origin = grant?.caller?.installedAt?.takeIf { it > 0 }
            ?.let { texts.text(AppsMsg.ORIGIN_INSTALLED, channel, clock.date(it)) } ?: channel
        return when {
            grant == null -> noAccess(channel, title, input, texts)
            grant.contacts == null -> {
                val count = choice.size
                // What an earlier installation left is shown here too, so that it can be deleted before deciding.
                AppsPage(AppsKind.ASKING, channel, title, texts.text(AppsMsg.PAGE_ASKS), origin,
                    people(title, saved, choice, input, texts),
                    groupsSwitch(groupsWanted, texts),
                    groups(channel, input, texts, title = null, whenStopped = false),
                    messages(channel, input, texts, whenStopped = false, onlyIfAny = true),
                    null, texts.text(AppsMsg.FOOTNOTE),
                    listOf(AppsPage.Button(texts.text(AppsMsg.REFUSE), AppsPageAction.REFUSE, go = false),
                        AppsPage.Button(if (count == 0) texts.text(AppsMsg.ALLOW) else texts.plural(AppsPlural.ALLOW_FOR, count, count),
                            AppsPageAction.ALLOW, go = true)))
            }
            else -> {
                val count = choice.size
                val buttons = if (choice == saved) emptyList() else listOf(
                    AppsPage.Button(texts.text(AppsMsg.UNDO), AppsPageAction.UNDO, go = false),
                    AppsPage.Button(if (count == 0) texts.text(AppsMsg.SAVE) else texts.plural(AppsPlural.SAVE_FOR, count, count),
                        AppsPageAction.SAVE, go = true))
                AppsPage(AppsKind.ALLOWED, channel, title, texts.text(AppsMsg.PAGE_ALLOWED), origin,
                    people(title, saved, choice, input, texts),
                    groupsSwitch(grant.groups, texts),
                    groups(channel, input, texts, title = null, whenStopped = true),
                    messages(channel, input, texts, whenStopped = true, onlyIfAny = false),
                    texts.text(AppsMsg.END), texts.text(AppsMsg.FOOTNOTE), buttons)
            }
        }
    }

    /** Messages that came for the built-in chat's name as for another app: nothing reads them, they can be deleted. */
    private fun chatKept(input: AppsInput, texts: AppsTexts): AppsPage {
        val messages = messages(CHAT, input, texts, whenStopped = true, onlyIfAny = true)
        val known = input.running && input.node.shares != null
        val intro = if (known && messages == null) AppsMsg.PAGE_GONE else AppsMsg.PAGE_CHAT_KEPT
        return AppsPage(AppsKind.NO_ACCESS, CHAT, CHAT, texts.text(intro), null, null, null, null, messages, null, null, emptyList())
    }

    private fun noAccess(channel: String, title: String, input: AppsInput, texts: AppsTexts): AppsPage {
        val groups = groups(channel, input, texts, texts.text(AppsMsg.GROUPS_LIST_TITLE), whenStopped = true)
        val messages = messages(channel, input, texts, whenStopped = true, onlyIfAny = true)
        val known = input.running && input.node.groups != null && input.node.shares != null
        val intro = if (known && groups == null && messages == null) AppsMsg.PAGE_GONE else AppsMsg.PAGE_NO_ACCESS
        return AppsPage(AppsKind.NO_ACCESS, channel, title, texts.text(intro), channel, null, null, groups, messages,
            null, null, emptyList())
    }

    private fun people(title: String, saved: Set<String>, choice: Set<String>, input: AppsInput, texts: AppsTexts): AppsPage.People {
        val people = input.people
        val known = people.orEmpty().associateBy { it.id }
        val twins = twins(people)
        val picks = people.orEmpty().sortedWith(compareBy({ name(it).lowercase() }, { it.id })).map { person ->
            val lines = listOfNotNull(SavedMessages.shortId(person.id).takeIf { person.id in twins },
                texts.text(AppsMsg.PERSON_BLOCKED).takeIf { person.blocked })
            pick(person.id, name(person), lines.joinToString("\n").ifEmpty { null }, person.id in choice, texts)
        } + (saved + choice).filter { it !in known && people != null }.sorted().map { id ->
            // Given to the app earlier, and no longer one of the owner's people: it can be taken away here.
            pick(id, SavedMessages.shortId(id), texts.text(AppsMsg.PERSON_GONE), id in choice, texts)
        }
        val note = when {
            people == null -> texts.text(AppsMsg.REACH_READING)
            picks.isEmpty() && input.peopleProblem == null -> texts.text(AppsMsg.REACH_NOBODY_ADDED)
            else -> null
        }
        return AppsPage.People(texts.text(AppsMsg.REACH_TITLE), texts.text(AppsMsg.REACH_TEXT, title), picks, note,
            input.peopleProblem?.let { texts.text(AppsMsg.PEOPLE_PROBLEM, FeedText.clean(it, PROBLEM_CAP)) })
    }

    private fun pick(id: String, name: String, text: String?, checked: Boolean, texts: AppsTexts) =
        AppsPage.Pick(id, name, text, checked, describe(name, text),
            texts.text(if (checked) AppsMsg.PERSON_CHOSEN else AppsMsg.PERSON_NOT_CHOSEN))

    private fun groupsSwitch(on: Boolean, texts: AppsTexts): AppsPage.Setting {
        val title = texts.text(AppsMsg.GROUPS_TITLE)
        val text = texts.text(AppsMsg.GROUPS_TEXT)
        return AppsPage.Setting(title, text, on, describe(title, text))
    }

    private fun groupsOf(channel: String, input: AppsInput): List<AppsGroup>? =
        input.node.groups?.filter { it.channel == channel }?.takeIf { input.running }

    /** The groups made in the app's channel, each of which opens the group's own page (forget it there). */
    private fun groups(channel: String, input: AppsInput, texts: AppsTexts, title: String?, whenStopped: Boolean): AppsPage.Groups? {
        if (!input.running) return if (whenStopped) AppsPage.Groups(title, emptyList(), texts.text(AppsMsg.GROUPS_STOPPED)) else null
        val rows = groupsOf(channel, input).orEmpty().sortedWith(compareBy({ groupName(it, texts).lowercase() }, { it.id })).map { group ->
            val name = groupName(group, texts)
            val text = texts.text(if (group.ownerIsMember) AppsMsg.GROUP_MEMBER else AppsMsg.GROUP_NOT_MEMBER)
            val attention = group.keyChangesPending.takeIf { it > 0 }?.let { texts.plural(AppsPlural.KEY_CHANGES, it, it) }
            AppsPage.GroupLine(group.id, name, text, attention, describe(name, text, attention))
        }
        return if (rows.isEmpty()) null else AppsPage.Groups(title, rows, null)
    }

    private fun groupName(group: AppsGroup, texts: AppsTexts): String =
        group.name?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }?.takeIf { it.isNotBlank() } ?: texts.text(AppsMsg.GROUP_NO_NAME)

    private fun messages(channel: String, input: AppsInput, texts: AppsTexts, whenStopped: Boolean, onlyIfAny: Boolean): AppsPage.Messages? {
        val title = texts.text(AppsMsg.MESSAGES_TITLE)
        if (!input.running) return if (whenStopped) AppsPage.Messages(title, texts.text(AppsMsg.MESSAGES_STOPPED), null, null, 0) else null
        if (input.node.shares == null) return null
        val share = share(channel, input)
        val count = share?.messages ?: 0
        val waiting = input.node.waiting?.get(channel)?.takeIf { it > 0 }
        if (onlyIfAny && count == 0) return null
        val limits = input.node.limits
        val lines = mutableListOf(if (count == 0) texts.text(AppsMsg.MESSAGES_NONE) else texts.text(AppsMsg.MESSAGES_USE,
            count, shareLimit(input), kib(share!!.bytes, texts), kib(limits?.shareBytes ?: DEFAULT_SHARE_BYTES, texts)))
        share?.expired?.takeIf { it > 0 }?.toInt()?.let { lines += texts.plural(AppsPlural.EXPIRED, it, it) }
        waiting?.let { lines += texts.plural(AppsPlural.WAITING, it, it) }
        return AppsPage.Messages(title, lines.joinToString(" "), texts.text(AppsMsg.MESSAGES_FULL).takeIf { share?.full == true },
            texts.text(AppsMsg.DELETE_MESSAGES).takeIf { count > 0 }, count)
    }

    private fun kib(bytes: Long, texts: AppsTexts) = texts.text(AppsMsg.KIB, ((bytes + 1023) / 1024).toInt())

    // Names.

    /** The name of an app as Android gives it, cleaned and cut; its package name when Android gives none. */
    fun title(channel: String, input: AppsInput): String =
        input.labels[channel]?.let { FeedText.clean(it, LABEL_CAP) }?.trim()?.takeIf { it.isNotEmpty() } ?: channel

    /** The letter on an app's square: the first letter of its name. */
    fun face(title: String): String {
        val first = title.trim().codePoints().findFirst().orElse('?'.code)
        return String(Character.toChars(first)).uppercase()
    }

    private fun name(person: AppsPerson) = person.name?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(person.id)

    private fun <T> byTitle(titles: Map<String, String>, channel: (T) -> String) =
        compareBy<T>({ titles.getValue(channel(it)).lowercase() }, { channel(it) })

    private fun describe(vararg parts: String?) = parts.filterNotNull().filter { it.isNotBlank() }
        .joinToString(". ") { it.replace("\n", ", ").trimEnd('.') } + "."

    private const val DEFAULT_SHARE = 16
    private const val DEFAULT_SHARE_BYTES = 512L * 1024
    /** The bridge's reason for a refused contact is shown, but cut. */
    private const val PROBLEM_CAP = 200

    /** "installed 14 December", with the year when it is not this one. */
    private class Dates(input: AppsInput) {
        private val zone = input.times.zone
        private val now = Instant.ofEpochMilli(input.nowMs).atZone(zone)
        private val thisYear = DateTimeFormatter.ofPattern("d MMMM", input.times.locale)
        private val otherYear = DateTimeFormatter.ofLocalizedDate(FormatStyle.LONG).withLocale(input.times.locale)

        fun date(ms: Long): String {
            val at = Instant.ofEpochMilli(ms).atZone(zone)
            return if (at.year == now.year) thisYear.format(at) else otherYear.format(at)
        }
    }
}
