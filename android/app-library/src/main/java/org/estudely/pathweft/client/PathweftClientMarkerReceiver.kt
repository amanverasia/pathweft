package org.estudely.pathweft.client

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * The D-15 marker (E-17): having this receiver for `PATHWEFT_CLIENT_APP` is how an app declares
 * itself a Pathweft client app, so Pathweft's `<queries>` entry for the same action makes
 * Android report the app's uninstall to Pathweft. It receives nothing and does nothing.
 */
class PathweftClientMarkerReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) = Unit
}
