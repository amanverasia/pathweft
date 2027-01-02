import java.io.File
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.application") }

val pathweftAbis = providers.gradleProperty("pathweftAbis").orElse("arm64-v8a").get().split(",")
val isolatedApproval = providers.gradleProperty("pathweftIsolatedApproval").orNull == "true"
// E-100: a debug app under its own name, for real link tests beside the apps that are already on a phone.
val linkTest = providers.gradleProperty("pathweftLinkTest").orNull == "true"
require(!(linkTest && isolatedApproval)) { "pathweftLinkTest and pathweftIsolatedApproval are different apps" }
require(pathweftAbis.isNotEmpty() && pathweftAbis.all { it in setOf("arm64-v8a", "x86_64") }) {
    "pathweftAbis must contain arm64-v8a and/or x86_64"
}
// delivery check (D-94): optional 32-hex app key read from a local file, never checked in or printed.
// E-100: the link test build goes to other people's phones and never carries the key, however it was given.
val checkAppKey = providers.gradleProperty("pathweftCheckAppKeyFile").orNull?.takeUnless { linkTest }?.let { path ->
    val keyFile = File(path).let { if (it.isAbsolute) it else rootProject.file(path) }
    require(keyFile.isFile) { "pathweftCheckAppKeyFile does not exist or is not a file" }
    val value = keyFile.readText().trim()
    require(Regex("^[0-9a-f]{32}$").matches(value)) {
        "pathweftCheckAppKeyFile must contain 32 lowercase hex characters"
    }
    value
} ?: ""

android {
    namespace = "org.estudely.pathweft"
    compileSdk = 37
    ndkVersion = "28.2.13676358"
    defaultConfig {
        // The app's name for Android and Google Play, fixed for ever. The namespace above is only the folder of the code.
        applicationId = "com.pathweft.app"
        minSdk = 26
        targetSdk = 37
        versionCode = 40
        versionName = "0.3.37"
        ndk { abiFilters += pathweftAbis }
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        manifestPlaceholders["pathweftLabel"] = "Pathweft"
        // delivery check (D-94)
        buildConfigField("String", "CHECK_APP_KEY", "\"$checkAppKey\"")
    }
    buildFeatures { buildConfig = true }
    if (linkTest) sourceSets.getByName("debug").manifest.srcFile("src/linktest/AndroidManifest.xml")
    buildTypes {
        getByName("debug") {
            // Another app for Android, so that a test build and the version from Google Play can be on one phone.
            applicationIdSuffix = if (isolatedApproval) ".approvaltest" else if (linkTest) ".linktest" else ".debug"
            manifestPlaceholders["pathweftLabel"] = if (isolatedApproval) "Pathweft approval test"
                else if (linkTest) "Pathweft link test" else "Pathweft test"
        }
        getByName("release") {
            // The names of our native functions go into the bundle, not onto the phones. Google Play then shows a crash
            // in the Rust code with the names of the functions.
            ndk { debugSymbolLevel = "SYMBOL_TABLE" }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

tasks.register("checkRustLibrary") {
    doLast {
        for (abi in pathweftAbis) {
            check(file("src/main/jniLibs/$abi/libpathweft_android.so").exists()) {
                "Build the shared Rust library first: python3 scripts/build_android.py --abi $abi"
            }
        }
    }
}
tasks.named("preBuild") { dependsOn("checkRustLibrary") }

dependencies {
    // QR decoding for contact cards: pure Java, Apache-2.0, no Google Play Services, no runtime dependencies.
    implementation("com.google.zxing:core:3.5.4")
    // E-133: Google Play's own update screen; does nothing without Google Play or when not installed from Play.
    implementation("com.google.android.play:app-update:2.1.0")
    // E-142 review: WebView ProxyController (process-wide dead proxy) to wall off the page viewer.
    implementation("androidx.webkit:webkit:1.18.0")
    testImplementation("junit:junit:4.13.2")
    // The Android stubs of org.json throw in JVM tests; the real library (same API) parses the node JSON there.
    testImplementation("org.json:json:20260814")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.uiautomator:uiautomator:2.3.0")
}

// BackupRulesTest reads these source files directly, so a change to them must rerun the unit tests.
tasks.withType<Test>().configureEach {
    inputs.files("src/main/AndroidManifest.xml", "src/main/res/xml/data_extraction_rules.xml", "src/main/res/xml/backup_rules.xml",
        "src/main/res/values/network.xml", "src/linktest/AndroidManifest.xml")
        .withPropertyName("backupRulesSources")
}
