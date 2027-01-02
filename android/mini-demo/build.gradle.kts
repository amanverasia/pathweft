import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.application") }

// Pathweft Mini: a small separate app showing that another app can send pages and shared
// state over Pathweft (demo). Built only with -PpathweftMiniDemo=true, beside the normal app.
// No INTERNET permission: pages are opened offline from the phone's own copy.
android {
    namespace = "org.estudely.pathweft.mini"
    compileSdk = 37
    defaultConfig {
        applicationId = "org.estudely.pathweft.mini"
        minSdk = 31
        targetSdk = 37
        versionCode = 1
        versionName = "0.1.0"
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
