import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { id("com.android.library") }

// Thin client library for other Android apps (E-17 part 2). No runtime dependency beyond the
// Kotlin standard library and Android itself. org.json is part of Android at runtime; the test
// copy below only keeps JVM tests off the throwing Android stubs, as in :app and :poc-chat.
android {
    namespace = "org.estudely.pathweft.client"
    compileSdk = 37
    defaultConfig {
        minSdk = 26
    }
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
