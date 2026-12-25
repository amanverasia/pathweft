package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

class LinkTestManifestTest {
    @Test fun theMeetupAppHasNoPartThatOtherAppsCanReach() {
        val document = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/linktest/AndroidManifest.xml"))
        fun element(name: String): Element = listOf("activity", "provider").flatMap { tag ->
            val all = document.getElementsByTagName(tag)
            (0 until all.length).map { all.item(it) as Element }
        }.single { it.getAttribute("android:name") == name }
        assertEquals("remove", element(".InviteLinkEntryActivity").getAttribute("tools:node"))
        assertEquals("remove", element(".AppAccessProvider").getAttribute("tools:node"))
        for (name in listOf(".MainActivity", ".DebugControlProvider")) {
            assertEquals(name, "android.permission.DUMP", element(name).getAttribute("android:permission"))
        }
    }
}
