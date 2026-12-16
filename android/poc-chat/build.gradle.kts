import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.application") }

val isolatedApproval = providers.gradleProperty("pathweftIsolatedApproval").orNull == "true"
// A debug build talks to the debug build of Pathweft, which is an app of its own.
val owners = mapOf("release" to "com.pathweft.app",
    "debug" to if (isolatedApproval) "com.pathweft.app.approvaltest" else "com.pathweft.app.debug")

android {
    namespace = "org.estudely.pathweft.pocchat"
    compileSdk = 37
    defaultConfig {
        applicationId = "org.estudely.pathweft.pocchat"
        minSdk = 26
        targetSdk = 37
        versionCode = 1
        versionName = "0.1.0"
    }
    buildTypes {
        for ((type, owner) in owners) getByName(type) {
            manifestPlaceholders["pathweftOwner"] = owner
            buildConfigField("String", "OWNER_PACKAGE", "\"$owner\"")
        }
    }
    buildFeatures { buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

dependencies {
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20260814")
}
