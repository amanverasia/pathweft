package org.estudely.pathweft.mini

import android.app.Application

/** Owns the one engine for the process and installs the page host factory. */
class MiniApp : Application() {
    lateinit var engine: MiniEngine
        private set

    override fun onCreate() {
        super.onCreate()
        engine = MiniEngine(this)
        engine.start()
        PageHosts.factory = { intent -> engine.hostForIntent(intent) }
    }
}
