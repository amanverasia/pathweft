package org.estudely.pathweft.client

import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Looper
import java.security.MessageDigest

/** True on an Android main thread. Off Android (JVM tests) there is none, so this is false. */
internal fun androidIsMainThread(): Boolean = try {
    Looper.myLooper() == Looper.getMainLooper()
} catch (_: Throwable) {
    false
}

/** The authority is held by another app than the verified Pathweft. The client maps this to INVALID_PROVIDER. */
internal class PathweftProviderOwnerException(message: String) : Exception(message)

/**
 * The owner check behind [AndroidPathweftTransport]: the app holding the provider authority
 * must be the verified package, or the call is refused. Another app can hold the authority
 * when an old Pathweft without a provider is installed, so the name alone is not enough.
 */
internal fun requireProviderOwner(resolvedPackage: String?, trustedPackage: String, authority: String) {
    if (resolvedPackage != trustedPackage) {
        throw PathweftProviderOwnerException(
            "Content provider $authority belongs to '${resolvedPackage ?: "nobody"}', not the verified $trustedPackage; refusing to call it",
        )
    }
}

/**
 * The real transport: `ContentResolver.call` on the trusted provider's authority, with a null
 * argument and the fields in a [Bundle], answered by the `result` string. The authority comes
 * from [verifier] on every call, so a provider swap is picked up (and refused) at once: before
 * each call the provider's owner is resolved and must be the verified package.
 */
class AndroidPathweftTransport(
    context: Context,
    private val verifier: PathweftProviderVerifier,
) : PathweftTransport {
    private val resolver = context.applicationContext.contentResolver
    private val packageManager: PackageManager = context.applicationContext.packageManager

    override fun call(method: String, fields: Map<String, Any>): String? {
        val trusted = verifier.check() as? ProviderCheck.Trusted ?: return null
        val resolved = packageManager.resolveContentProvider(trusted.authority, 0)
        requireProviderOwner(resolved?.packageName, trusted.packageName, trusted.authority)
        val extras = Bundle()
        for ((key, value) in fields) {
            when (value) {
                is String -> extras.putString(key, value)
                is Int -> extras.putInt(key, value)
                is Long -> extras.putLong(key, value)
                else -> throw IllegalArgumentException("Unsupported field type for '$key'")
            }
        }
        val authority = Uri.parse("content://${trusted.authority}")
        return resolver.call(authority, method, null, extras)?.getString("result")
    }
}

/**
 * Package and signing-certificate check against [PathweftClientOptions]. The release package
 * must be signed with a pinned release signer. Debug packages are considered only when
 * [PathweftClientOptions.allowDebugBuild] is set: then a pinned debug signer must match, or,
 * with no pin given, any signer counts (local development only — see the options doc). The
 * first trusted candidate in release-then-debug order wins ([selectTrustedProvider]); if none
 * is trusted the answer is NOT_INSTALLED when no candidate is installed at all, and
 * INVALID_PROVIDER when one is installed but signed by nobody trusted.
 */
class AndroidPathweftVerifier(
    context: Context,
    private val options: PathweftClientOptions,
) : PathweftProviderVerifier {
    private val packageManager: PackageManager = context.applicationContext.packageManager

    override fun check(): ProviderCheck {
        val candidates = listOf(RELEASE_PACKAGE) + if (options.allowDebugBuild) DEBUG_PACKAGES else emptyList()
        val installed = candidates.mapNotNull { name ->
            installedSigners(name)?.let { name to it }
        }
        return selectTrustedProvider(installed, options)
    }

    /** Lowercase hex SHA-256 of each signer of [packageName], or null when it is not installed. */
    @Suppress("DEPRECATION")
    private fun installedSigners(packageName: String): Set<String>? {
        val info = try {
            if (Build.VERSION.SDK_INT >= 28) {
                packageManager.getPackageInfo(packageName, PackageManager.GET_SIGNING_CERTIFICATES)
            } else {
                packageManager.getPackageInfo(packageName, PackageManager.GET_SIGNATURES)
            }
        } catch (_: PackageManager.NameNotFoundException) {
            return null
        }
        val signatures = if (Build.VERSION.SDK_INT >= 28) {
            val signing = info.signingInfo ?: return emptySet()
            if (signing.hasMultipleSigners()) signing.apkContentsSigners
            else signing.signingCertificateHistory?.takeLast(1)?.toTypedArray()
        } else {
            info.signatures
        } ?: return emptySet()
        return signatures.map { signature ->
            MessageDigest.getInstance("SHA-256").digest(signature.toByteArray())
                .joinToString("") { "%02x".format(it) }
        }.toSet()
    }
}

/**
 * The platform-independent core of [AndroidPathweftVerifier]: given the installed candidate
 * packages and their signer fingerprints (lowercase hex, colons tolerated), pick the first
 * trusted one in order — the release package pinned by [PathweftClientOptions], then (only
 * when debug builds are allowed) a debug package, pinned or, with no pin, any signer.
 * Nothing installed is [PathweftError.Kind.NOT_INSTALLED]; installed but untrusted is
 * [PathweftError.Kind.INVALID_PROVIDER].
 */
internal fun selectTrustedProvider(
    installed: List<Pair<String, Set<String>>>,
    options: PathweftClientOptions,
): ProviderCheck {
    fun normalized(values: Set<String>): Set<String> =
        values.map { it.lowercase().replace(":", "") }.toSet()

    val releasePins = normalized(options.releaseSignerSha256Hex)
    val debugPins = normalized(options.debugSignerSha256Hex)
    val candidates = if (options.allowedPackage == null) installed
        else installed.filter { it.first == options.allowedPackage }
    for ((packageName, signers) in candidates) {
        val trusted = when (packageName) {
            RELEASE_PACKAGE -> normalized(signers).any { it in releasePins }
            in DEBUG_PACKAGES -> options.allowDebugBuild &&
                (debugPins.isEmpty() || normalized(signers).any { it in debugPins })
            else -> false
        }
        if (trusted) {
            return ProviderCheck.Trusted(packageName, "$packageName.apps", normalized(signers))
        }
    }
    return if (candidates.isEmpty()) {
        val named = options.allowedPackage
        ProviderCheck.Rejected(
            PathweftError(
                PathweftError.Kind.NOT_INSTALLED,
                if (named == null) "Pathweft is not installed on this phone"
                else "The named Pathweft build ($named) is not installed on this phone",
            ),
        )
    } else {
        ProviderCheck.Rejected(
            PathweftError(
                PathweftError.Kind.INVALID_PROVIDER,
                "The app named ${candidates.first().first} is not the real Pathweft (wrong signing certificate)",
            ),
        )
    }
}
