import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.application") }

val isolatedApproval = providers.gradleProperty("pathweftIsolatedApproval").orNull == "true"
val ownerPackage = if (isolatedApproval) "com.pathweft.app.approvaltest" else "com.pathweft.app.debug"

android {
    namespace = "org.estudely.approvalprobe"
    compileSdk = 37
    defaultConfig {
        applicationId = if (isolatedApproval) "org.estudely.approvalprobe.isolated" else "org.estudely.approvalprobe"
        minSdk = 26
        targetSdk = 37
        manifestPlaceholders["pathweftOwner"] = ownerPackage
        buildConfigField("String", "OWNER_PACKAGE", "\"$ownerPackage\"")
    }
    buildFeatures { buildConfig = true }
    flavorDimensions += "caller"
    productFlavors {
        create("first") {
            dimension = "caller"
            applicationIdSuffix = ".first"
        }
        create("second") {
            dimension = "caller"
            applicationIdSuffix = ".second"
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }
