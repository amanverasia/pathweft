package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class LinkTestFilesTest {
    @get:Rule val temporary = TemporaryFolder()

    @Test fun `every finished run stays, the oldest first, and nothing else is offered`() {
        val cache = temporary.root
        assertEquals(emptyList<File>(), LinkTestFiles.results(cache))
        val folder = File(cache, LinkTestFiles.FOLDER).apply { mkdirs() }
        fun file(name: String, modified: Long) = File(folder, name).apply { writeText("{}"); setLastModified(modified) }
        file("pathweft-link-test-7.json", 2_000_000)
        file("pathweft-link-test-12.json", 1_000_000)
        file("part", 3_000_000)
        assertEquals(listOf("pathweft-link-test-12.json", "pathweft-link-test-7.json"),
            LinkTestFiles.results(cache).map { it.name })
    }
}
