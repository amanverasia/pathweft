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
}
