package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.Dialog
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.text.Html
import android.text.method.LinkMovementMethod
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/** Whether the person has agreed to the terms of use, and what a report to the project says. */
internal object Terms {
    /** Raise this when the terms change in a way that matters. Then everybody is asked again. */
    const val VERSION = 3
    const val CONTACT = "support@pathweft.com"

    private fun preferences(context: Context) = context.getSharedPreferences("terms", 0)

    fun agreed(context: Context): Boolean = covers(preferences(context).getInt("agreed", 0))

    /** Whether having agreed to version [agreed] is enough for these terms. */
    fun covers(agreed: Int): Boolean = agreed >= VERSION

    fun agreedToOlder(context: Context): Boolean =
        agreedToOlder(preferences(context).getInt("agreed", 0))

    /**
     * Whether the person agreed to an earlier version of the terms, but not to the current
     * one. 0 says only that there is no agreement to fall back on (never agreed, or withdrawn
     * by "Delete my sent results & close"), so it is not this case.
     */
    fun agreedToOlder(agreed: Int): Boolean = agreed in 1 until VERSION

    fun agree(context: Context) = preferences(context).edit().putInt("agreed", VERSION).apply()

    // testing telemetry (D-118): synchronous revoke so closing immediately cannot lose withdrawal.
    @android.annotation.SuppressLint("ApplySharedPref")
    fun revoke(context: Context): Boolean = preferences(context).edit().putInt("agreed", 0).commit()

    /** Who or what it is about, in public IDs, and the versions. The person sees and can change all of it in the mail app. */
    fun reportDetails(about: String?, app: String, android: String): String =
        listOfNotNull(about?.let { "About: $it" }, "Pathweft $app, Android $android").joinToString("\n")
}

/**
 * The terms of use before the first message, both texts to read without internet (`assets`, written by
 * `scripts/app_texts.py`), and reports by e-mail. There is no server of ours that a report could go to.
 */
internal class TermsDialogs(private val activity: Activity) {
    private var first: Dialog? = null

    /** Pathweft cannot be used before the person has agreed. */
    fun askOnce(onAgreed: () -> Unit) {
        if (Terms.agreed(activity)) return onAgreed()
        if (first?.isShowing == true) return
        val links = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            val padding = (16 * resources.displayMetrics.density).toInt()
            setPadding(padding, 0, padding, 0)
            for ((view, title, asset) in listOf(Triple(R.id.terms_open, R.string.terms_title, TERMS),
                Triple(R.id.privacy_open, R.string.privacy_title, PRIVACY))) {
                addView(Button(activity, null, android.R.attr.borderlessButtonStyle).apply {
                    id = view
                    isAllCaps = false
                    setText(title)
                    setOnClickListener { show(title, asset) }
                })
            }
        }
        val words = activity.safeText(activity.getString(R.string.terms_first_text))
        first = activity.safeDialog(activity.getString(R.string.terms_first_title), listOf(words, links), listOf(
            SafeButton(Dialog.BUTTON_NEGATIVE, activity.getString(R.string.terms_close)) { activity.finish() },
            SafeButton(Dialog.BUTTON_POSITIVE, activity.getString(R.string.terms_agree)) {
                Terms.agree(activity)
                // After new terms, a network that was on before the update runs again once the person agrees.
                if (!PathweftService.active && NodeController.networkWanted(activity)) {
                    try { activity.startForegroundService(Intent(activity, PathweftService::class.java)) } catch (_: Exception) { }
                }
                onAgreed()
            },
        ), cancelable = false).apply { show() }
    }

    fun close() { first?.dismiss(); first = null }

    fun showTerms() = show(R.string.terms_title, TERMS)

    fun showPrivacy() = show(R.string.privacy_title, PRIVACY)

    private fun show(title: Int, asset: String) {
        val document = activity.safeText(
            Html.fromHtml(activity.assets.open(asset).bufferedReader().use { it.readText() }, Html.FROM_HTML_MODE_LEGACY),
        ).apply {
            id = R.id.terms_document
            textSize = 15f
            movementMethod = LinkMovementMethod.getInstance()
        }
        activity.safeDialog(activity.getString(title), listOf(document),
            listOf(SafeButton(Dialog.BUTTON_POSITIVE, activity.getString(R.string.terms_close)))).show()
    }

    /** [about]: the public ID of a person or a group, or null. [message]: its text, if one was chosen. */
    fun report(about: String? = null, message: String? = null) {
        val words = activity.safeText(activity.getString(R.string.report_text, Terms.CONTACT))
        activity.safeDialog(activity.getString(R.string.report_title), listOf(words), listOf(
            SafeButton(Dialog.BUTTON_NEGATIVE, activity.getString(android.R.string.cancel)),
            SafeButton(Dialog.BUTTON_POSITIVE, activity.getString(R.string.report_write)) { write(about, message) },
        )).show()
    }

    private fun write(about: String?, message: String?) {
        val details = Terms.reportDetails(about, BuildConfig.VERSION_NAME, Build.VERSION.RELEASE)
        val mail = Intent(Intent.ACTION_SENDTO, Uri.parse("mailto:" + Terms.CONTACT))
            .putExtra(Intent.EXTRA_EMAIL, arrayOf(Terms.CONTACT))
            .putExtra(Intent.EXTRA_SUBJECT, activity.getString(R.string.report_subject))
            .putExtra(Intent.EXTRA_TEXT, activity.getString(R.string.report_body, message.orEmpty(), details))
        try { activity.startActivity(mail) } catch (_: ActivityNotFoundException) {
            AlertDialog.Builder(activity).setTitle(R.string.report_title).setMessage(R.string.report_no_mail)
                .setView(TextView(activity).apply {
                    text = Terms.CONTACT
                    textSize = 18f
                    setTextIsSelectable(true)
                    val padding = (24 * resources.displayMetrics.density).toInt()
                    setPadding(padding, 0, padding, 0)
                }).setPositiveButton(R.string.terms_close, null).show()
        }
    }

    private companion object {
        const val TERMS = "terms.html"
        const val PRIVACY = "privacy.html"
    }
}
