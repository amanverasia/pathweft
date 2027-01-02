pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories { google(); mavenCentral() }
}
rootProject.name = "Pathweft"
include(":app")
if (providers.gradleProperty("pathweftApprovalProbe").isPresent) {
    include(":approval-probe")
}
if (providers.gradleProperty("pathweftPocChat").isPresent) {
    include(":poc-chat")
    // poc-chat is built on the library, so the library comes with it.
    include(":app-library")
}
if (providers.gradleProperty("pathweftAppLibrary").isPresent) {
    include(":app-library")
}
if (providers.gradleProperty("pathweftMiniDemo").isPresent) {
    include(":mini-demo")
    // mini-demo is built on the library, so the library comes with it.
    include(":app-library")
}
