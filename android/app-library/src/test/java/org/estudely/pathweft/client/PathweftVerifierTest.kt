package org.estudely.pathweft.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File

class PathweftVerifierTest {
    @Test fun releaseFingerprintIs64LowercaseHexAndMatchesReleaseDoc() {
        assertTrue(
            "fingerprint must be 64 lowercase hex characters, is ${RELEASE_SIGNER_SHA256_HEX.length}",
            Regex("[0-9a-f]{64}").matches(RELEASE_SIGNER_SHA256_HEX),
        )
        assertEquals(ARK_FINGERPRINT_LITERAL, RELEASE_SIGNER_SHA256_HEX)

        // The same value, read from docs/release.md where the owner recorded it (D-59).
        val doc = File("../../docs/release.md").readText()
        val colonFingerprint = Regex("(?m)^\\s*([0-9A-F]{2}(?::[0-9A-F]{2}){31})\\s*$")
            .find(doc)?.groupValues?.get(1)?.lowercase()?.replace(":", "")
            ?: fail("no colon fingerprint found in docs/release.md")
        assertEquals(colonFingerprint, RELEASE_SIGNER_SHA256_HEX)
    }

    @Test fun knownArkCertificateIsTrusted() {
        val check = selectTrustedProvider(
            installed = listOf(RELEASE_PACKAGE to setOf(ARK_FINGERPRINT_LITERAL)),
            options = PathweftClientOptions(),
        )
        val trusted = check as ProviderCheck.Trusted
        assertEquals(RELEASE_PACKAGE, trusted.packageName)
        assertEquals("$RELEASE_PACKAGE.apps", trusted.authority)
        assertEquals(setOf(ARK_FINGERPRINT_LITERAL), trusted.signerSha256Hex)
    }

    @Test fun colonSpelledFingerprintAlsoMatches() {
        val colon = ARK_FINGERPRINT_LITERAL.chunked(2).joinToString(":").uppercase()
        val check = selectTrustedProvider(
            installed = listOf(RELEASE_PACKAGE to setOf(colon)),
            options = PathweftClientOptions(),
        )
        assertTrue(check is ProviderCheck.Trusted)
    }

    @Test fun wrongSignerAndNothingInstalledAreRefused() {
        val impostor = selectTrustedProvider(
            installed = listOf(RELEASE_PACKAGE to setOf("00".repeat(32))),
            options = PathweftClientOptions(),
        ) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, impostor.error.kind)

        val missing = selectTrustedProvider(installed = emptyList(), options = PathweftClientOptions())
            as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.NOT_INSTALLED, missing.error.kind)
    }

    @Test fun debugBuildsNeedOptInAndThenAPinOrAnySigner() {
        val debugCert = "ab".repeat(32)
        val installed = listOf("com.pathweft.app.debug" to setOf(debugCert))

        val notAllowed = selectTrustedProvider(installed, PathweftClientOptions()) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, notAllowed.error.kind)

        val pinned = selectTrustedProvider(
            installed,
            PathweftClientOptions(allowDebugBuild = true, debugSignerSha256Hex = setOf(debugCert)),
        )
        assertEquals("com.pathweft.app.debug", (pinned as ProviderCheck.Trusted).packageName)

        val wrongPin = selectTrustedProvider(
            installed,
            PathweftClientOptions(allowDebugBuild = true, debugSignerSha256Hex = setOf("00".repeat(32))),
        ) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, wrongPin.error.kind)

        val unpinned = selectTrustedProvider(installed, PathweftClientOptions(allowDebugBuild = true))
        assertTrue(unpinned is ProviderCheck.Trusted)
    }

    @Test fun linktestBuildIsNeverTrusted() {
        val check = selectTrustedProvider(
            installed = listOf("com.pathweft.app.linktest" to setOf("ab".repeat(32))),
            options = PathweftClientOptions(allowDebugBuild = true),
        ) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, check.error.kind)
    }

    @Test fun providerOwnerMustBeTheVerifiedPackage() {
        requireProviderOwner(RELEASE_PACKAGE, RELEASE_PACKAGE, "$RELEASE_PACKAGE.apps")

        for (resolved in listOf("com.example.impostor", null)) {
            try {
                requireProviderOwner(resolved, RELEASE_PACKAGE, "$RELEASE_PACKAGE.apps")
                fail("expected refusal for owner $resolved")
            } catch (expected: PathweftProviderOwnerException) {
                assertTrue(expected.message!!.contains("refusing to call it"))
            }
        }
    }

    @Test fun allowedPackageNarrowsToOnePackageWithoutWeakeningSigners() {
        val debugCert = "ab".repeat(32)
        val installed = listOf(
            RELEASE_PACKAGE to setOf(ARK_FINGERPRINT_LITERAL),
            "com.pathweft.app.approvaltest" to setOf(debugCert),
        )
        val options = PathweftClientOptions(
            allowDebugBuild = true,
            debugSignerSha256Hex = setOf(debugCert),
            allowedPackage = "com.pathweft.app.approvaltest",
        )
        val trusted = selectTrustedProvider(installed, options) as ProviderCheck.Trusted
        assertEquals("com.pathweft.app.approvaltest", trusted.packageName)

        // The named package with a wrong signer is still refused, even though release is trusted.
        val wrong = selectTrustedProvider(
            listOf(RELEASE_PACKAGE to setOf(ARK_FINGERPRINT_LITERAL), "com.pathweft.app.approvaltest" to setOf("00".repeat(32))),
            options,
        ) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, wrong.error.kind)

        // And when the named package is absent, that is NOT_INSTALLED, not a fall-through.
        val absent = selectTrustedProvider(
            listOf(RELEASE_PACKAGE to setOf(ARK_FINGERPRINT_LITERAL)),
            options,
        ) as ProviderCheck.Rejected
        assertEquals(PathweftError.Kind.NOT_INSTALLED, absent.error.kind)
        assertTrue(absent.error.message.contains("com.pathweft.app.approvaltest"))
    }
}
