package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONObject

/**
 * The list of people (D-56): everybody the owner added, by name, and below them the blocked ones, which the Network
 * screen leaves out. A tap opens the page of the person ([PersonActivity]), where they can be blocked, unblocked,
 * renamed and reported; nothing on this list does that by itself (E-14 moved there).
 */
class ContactsActivity : Activity() {
    private val handler = Handler(Looper.getMainLooper())
    private val texts by lazy { PersonResourceTexts(resources) }
    private lateinit var look: Look
    private lateinit var list: LinearLayout
    private lateinit var activeList: LinearLayout
    private lateinit var blockedList: LinearLayout
    private var renderSeq = 0
    private var shown: List<PersonModel.PeopleItem>? = null
    /** The last read that worked: a later one that fails keeps it on the list, with the error above it. */
    private var lastRead: PersonListRead.Result.Read? = null
    private var flowStatus: PairStatus? = null
    private var oneSidedReading = false
    private val oneSidedTick = object : Runnable {
        override fun run() {
            readOneSided(renderSeq)
            handler.postDelayed(this, ONE_SIDED_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        look = Look(this)
        val head = PersonHead(this, look, back = { finish() }, more = null)
        head.title.setText(R.string.person_people_title)
        activeList = LinearLayout(this).apply { id = R.id.contacts_active_list; orientation = LinearLayout.VERTICAL }
        blockedList = LinearLayout(this).apply { id = R.id.contacts_blocked_list; orientation = LinearLayout.VERTICAL }
        list = LinearLayout(this).apply {
            id = R.id.contacts_screen_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, look.px(4f), 0, look.px(24f))
            addView(activeList, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(blockedList, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@ContactsActivity).apply { addView(list) }, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        })
    }

    /** Read again each time: a person may have been blocked, unblocked or renamed on their page meanwhile. */
    override fun onResume() {
        super.onResume()
        val seq = ++renderSeq
        oneSidedReading = false
        read(seq)
        readOneSided(seq)
        handler.removeCallbacks(oneSidedTick)
        handler.postDelayed(oneSidedTick, ONE_SIDED_MS)
    }

    override fun onPause() {
        renderSeq++
        oneSidedReading = false
        handler.removeCallbacksAndMessages(null)
        super.onPause()
    }

    private fun items(sections: ContactBlocks.Sections?, problem: String?, failed: String? = null): List<PersonModel.PeopleItem> =
        PersonModel.people(sections, problem, texts, failed, flow = { key, id ->
            ContactFlow.status(key, id, NodeController.legacyOneSidedMarks, flowStatus)
        })

    private fun readOneSided(seq: Int) {
        if (oneSidedReading) return
        oneSidedReading = true
        NodeController.pairAsk("pair_status", JSONObject().put("qr_visible", false)) { reply ->
            ifOpen {
                if (seq != renderSeq) { oneSidedReading = false; return@ifOpen }
                oneSidedReading = false
                if (reply.optBoolean("ok")) {
                    val parsed = reply.optJSONObject("result")?.let { PairStatus.parse(it) }
                    if (parsed != null) flowStatus = parsed
                }
                // Re-render from the last read so old-card marks cleared meanwhile disappear too.
                lastRead?.let { show(items(it.sections, it.problem)) }
            }
        }
    }

    /** A read that fails says so and is tried again a little later, while the list is in front. */
    private fun read(seq: Int) {
        PersonListRead.load(this) { result ->
            ifOpen {
                if (seq != renderSeq) return@ifOpen
                show(when (result) {
                    is PersonListRead.Result.Read -> {
                        lastRead = result
                        items(result.sections, result.problem)
                    }
                    is PersonListRead.Result.Failed -> {
                        handler.postDelayed({ if (seq == renderSeq) read(seq) }, RETRY_MS)
                        items(lastRead?.sections, lastRead?.problem, failed = result.error)
                    }
                })
            }
        }
    }

    private fun show(items: List<PersonModel.PeopleItem>) {
        if (items == shown) return
        shown = items
        activeList.removeAllViews()
        blockedList.removeAllViews()
        var target = activeList
        for (item in items) {
            if (item is PersonModel.PeopleItem.Heading) target = blockedList
            target.addView(when (item) {
                is PersonModel.PeopleItem.Heading -> look.personListHeading(this, item.text)
                is PersonModel.PeopleItem.Note -> look.personListNote(this, item.text)
                is PersonModel.PeopleItem.Person -> PersonListRow(this, look) { open(it) }.apply { bind(item) }
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
    }

    private fun open(id: String) {
        val name = (shown.orEmpty().firstOrNull { it is PersonModel.PeopleItem.Person && it.id == id } as? PersonModel.PeopleItem.Person)?.name
        startActivity(Intent(this, PersonActivity::class.java).putExtra(PersonActivity.EXTRA_CONTACT, id)
            .putExtra(PersonActivity.EXTRA_NAME, name))
    }

    private companion object {
        const val RETRY_MS = 2_000L
        const val ONE_SIDED_MS = 2_000L
    }
}
