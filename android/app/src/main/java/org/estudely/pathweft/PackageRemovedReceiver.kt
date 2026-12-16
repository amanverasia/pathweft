package org.estudely.pathweft

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Android reports that an app was uninstalled: its inbox messages and the stored text of its groups are deleted at
 * once and its approval ends (app-interface decision 8, E-15, D-17). A revoked app keeps its messages until they
 * expire. Pathweft never guesses that an app is gone from a failed package lookup, since an app it cannot see may
 * still be installed, or not installed yet with messages waiting for it. Besides this broadcast, only a new
 * installation asking for access shows that an older one is gone ([AppAccessRegistry.request]).
 */
class PackageRemovedReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_PACKAGE_FULLY_REMOVED) return
        val name = intent.data?.schemeSpecificPart ?: return
        if (!AppAccessProtocol.isAppChannel(name)) return
        // Nobody hears an error here. After a failed save the cleanup still runs while this process lives, and a new
        // installation that asks for access starts it again.
        try { AppAccess.forgetUninstalled(context, name) } catch (_: Exception) { }
    }
}
