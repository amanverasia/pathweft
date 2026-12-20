package org.estudely.pathweft

import android.content.Context
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.os.Build
import java.security.MessageDigest
import org.json.JSONObject

internal fun sha256Hex(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

@Suppress("DEPRECATION")
internal fun installedAppCaller(context: Context, name: String, expectedUid: Int? = null): AppCaller {
    require(AppAccessProtocol.isAppChannel(name)) { "Unsupported app channel name" }
    val manager = context.packageManager
    val flags = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
        else PackageManager.GET_SIGNATURES
    val info = manager.getPackageInfo(name, flags)
    val uid = requireNotNull(info.applicationInfo).uid
    require(
        uid >= 10_000 && uid != context.applicationInfo.uid &&
            (expectedUid == null || uid == expectedUid) && info.sharedUserId == null,
    ) {
        "This app's Android identity cannot be verified"
    }
    val signatures = if (Build.VERSION.SDK_INT >= 28) {
        val signing = requireNotNull(info.signingInfo)
        if (signing.hasMultipleSigners()) signing.apkContentsSigners
        else signing.signingCertificateHistory?.takeLast(1)?.toTypedArray()
    } else info.signatures
    val signers = requireNotNull(signatures).map { sha256Hex(it.toByteArray()) }.sorted()
    require(signers.isNotEmpty()) { "This app has no verified signing certificate" }
    return AppCaller(name, signers, info.firstInstallTime)
}

private class SharedPrefsStore(private val prefs: SharedPreferences) : KeyValueStore {
    override fun getString(key: String, default: String?): String? = prefs.getString(key, default)

    override fun putString(key: String, value: String): Boolean =
        prefs.edit().putString(key, value).commit()

    override fun putStrings(entries: Map<String, String>): Boolean =
        prefs.edit().apply { entries.forEach { (k, v) -> putString(k, v) } }.commit()
}

/** Both the Binder provider and the owner activity use this private, serialized registry. */
internal object AppAccess {
    const val MAX_CONTACTS = AppAccessRegistry.MAX_CONTACTS
    private val registry = AppAccessRegistry()

    private fun store(context: Context): KeyValueStore =
        SharedPrefsStore(context.getSharedPreferences("app_access", Context.MODE_PRIVATE))

    fun list(context: Context): List<AppGrant> = registry.list(store(context))

    fun grant(context: Context, caller: AppCaller): AppGrant? = registry.grant(store(context), caller)

    fun request(context: Context, caller: AppCaller): Boolean =
        registry.request(store(context), caller) { noteRemoved(context, caller.packageName) }

    fun approve(context: Context, caller: AppCaller, contacts: List<String>) =
        registry.approve(store(context), caller, contacts) { installedAppCaller(context, it) }

    fun setGroups(context: Context, caller: AppCaller, enabled: Boolean) =
        registry.setGroups(store(context), caller, enabled)

    fun setAsideForOldIdentity(context: Context, folder: String) =
        registry.setAsideForOldIdentity(store(context), folder)

    fun revoke(context: Context, caller: AppCaller) = registry.revoke(store(context), caller)

    fun pendingCancels(context: Context) = registry.pendingCancels(store(context))

    fun cancelWaiting(context: Context, name: String, cancel: () -> Boolean) =
        registry.cancelWaiting(store(context), name, cancel)

    fun queue(context: Context, name: String, save: () -> JSONObject) = registry.queue(store(context), name, save)

    /** A deleted contact leaves every app's grant (E-66). */
    fun removeContact(context: Context, contact: String): Int = registry.removeContact(store(context), contact)

    fun forgetUninstalled(context: Context, name: String) {
        val installed = try { installedAppCaller(context, name) } catch (_: Exception) { null }
        registry.forgetUninstalled(store(context), name, installed) { noteRemoved(context, name) }
    }

    private fun noteRemoved(context: Context, name: String) {
        NodeController.initialize(context)
        NodeController.noteAppRemoved(name)
    }
}
