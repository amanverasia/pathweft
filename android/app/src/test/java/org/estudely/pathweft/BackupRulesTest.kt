package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

/**
 * S-7 (Android review A-1): keys, sessions, messages and settings must never leave the phone through
 * cloud backup or device-to-device transfer. `allowBackup="false"` covers Android 11 and older and
 * cloud backup; on Android 12+ only `dataExtractionRules` stops device-to-device transfer.
 */
class BackupRulesTest {
    private fun xml(path: String): Element =
        DocumentBuilderFactory.newInstance().apply { isNamespaceAware = true }
            .newDocumentBuilder().parse(File(path)).documentElement

    @Test fun backupAndDeviceTransferExcludeEveryDomain() {
        val android = "http://schemas.android.com/apk/res/android"
        val application = xml("src/main/AndroidManifest.xml").getElementsByTagName("application").item(0) as Element
        assertEquals("false", application.getAttributeNS(android, "allowBackup"))
        assertEquals("@xml/data_extraction_rules", application.getAttributeNS(android, "dataExtractionRules"))
        assertEquals("@xml/backup_rules", application.getAttributeNS(android, "fullBackupContent"))

        val rules = xml("src/main/res/xml/data_extraction_rules.xml")
        val domains = setOf("root", "file", "database", "sharedpref", "external",
            "device_root", "device_file", "device_database", "device_sharedpref")
        val sections = listOf("cloud-backup", "device-transfer").map { it to rules.getElementsByTagName(it).item(0) as Element } +
            ("full-backup-content (Android 11 and older)" to xml("src/main/res/xml/backup_rules.xml"))
        for ((section, element) in sections) {
            val children = (0 until element.childNodes.length).map { element.childNodes.item(it) }
                .filterIsInstance<Element>()
            assertEquals("$section has only exclusions", setOf("exclude"), children.map { it.tagName }.toSet())
            assertEquals("$section excludes whole domains", setOf("."), children.map { it.getAttribute("path") }.toSet())
            assertEquals("$section excludes every domain", domains, children.map { it.getAttribute("domain") }.toSet())
        }
    }
}
