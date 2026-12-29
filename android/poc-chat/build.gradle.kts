import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.application") }

val isolatedApproval = providers.gradleProperty("pathweftIsolatedApproval").orNull == "true"

// Proof that the app-library is enough for a third-party chat app (E-17 part 2): this module
// keeps only its screen and its local history store. A debug build talks to a debug Pathweft,
// a release build only to the release-signing Pathweft, via the library's options.
android {
    namespace = "org.estudely.pathweft.pocchat"
    compileSdk = 37
    defaultConfig {
        applicationId = "org.estudely.pathweft.pocchat"
        minSdk = 26
        targetSdk = 37
        versionCode = 1
        versionName = "0.1.0"
        // With -PpathweftIsolatedApproval=true a debug poc-chat talks only to the approval-test
        // Pathweft (the old owner switch), through the library's allowedPackage option.
        buildConfigField("boolean", "ISOLATED_APPROVAL", isolatedApproval.toString())
    }
    buildFeatures { buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

dependencies {
    implementation(project(":app-library"))
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20260814")
}
