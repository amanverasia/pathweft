package org.estudely.pathweft.pocchat

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * The Kotlin code block in docs/app-library.md and the compiled copy in DocsExample.kt must
 * stay the same code (comments and whitespace aside), so the doc cannot drift from the API.
 */
class DocsExampleTest {
    private fun normalize(code: String): String = code.lines()
        .joinToString("\n") { line -> line.substringBefore("//") }
        .filter { !it.isWhitespace() }

    @Test fun docsExampleMatchesTheCompiledCopy() {
        val doc = File("../../docs/app-library.md").readText()
        val blockStart = doc.indexOf("```kotlin\n")
        val exampleStart = doc.indexOf("val executor", blockStart)
        assertTrue("docs/app-library.md has no example block", blockStart >= 0 && exampleStart > blockStart)
        val docCode = doc.substring(exampleStart, doc.indexOf("\n```", exampleStart))

        val compiled = File("src/main/java/org/estudely/pathweft/pocchat/DocsExample.kt").readText()
        val regionStart = compiled.indexOf("// <docs-example>") + "// <docs-example>".length
        val regionEnd = compiled.indexOf("// </docs-example>")
        assertTrue("DocsExample.kt lost its markers", regionStart > 0 && regionEnd > regionStart)
        val compiledCode = compiled.substring(regionStart, regionEnd)
            .lines().joinToString("\n") { line -> if (line.startsWith("        ")) line.substring(8) else line }

        assertEquals(normalize(docCode), normalize(compiledCode))
    }
}
