allprojects {
    repositories {
        google()
        mavenCentral()
    }
}

val newBuildDir: Directory =
    rootProject.layout.buildDirectory
        .dir("../../build")
        .get()
rootProject.layout.buildDirectory.value(newBuildDir)

subprojects {
    val newSubprojectBuildDir: Directory = newBuildDir.dir(project.name)
    project.layout.buildDirectory.value(newSubprojectBuildDir)
}
subprojects {
    project.evaluationDependsOn(":app")
}

// A tree whose Kotlin was compiled incrementally may hold an empty plugin jar that Gradle
// still calls up to date (gradle.properties, kotlin.incremental). Changing this input makes
// every Kotlin task rebuild once in full; bump it if that ever has to happen again.
subprojects {
    tasks.withType<org.jetbrains.kotlin.gradle.tasks.KotlinCompile>().configureEach {
        inputs.property("hollowKotlinFullBuild", 3)
    }
}

// Gradle 9 removed Project.exec, and every cargokit copy (ours in rust_builder/, and the ones
// super_native_extensions 0.9.1 and irondash_engine_context 0.5.5 ship in the pub cache) builds
// its Rust with `project.exec { }` at execution time. A closure-valued extra property answers
// that call, so no pub-cache file needs patching; drop it once all three use ExecOperations.
interface HollowExecOperations {
    @get:javax.inject.Inject
    val execOperations: org.gradle.process.ExecOperations
}

subprojects {
    val ops = objects.newInstance<HollowExecOperations>().execOperations
    extra["exec"] =
        object : groovy.lang.Closure<org.gradle.process.ExecResult>(this) {
            @Suppress("unused") // Groovy calls doCall by name.
            fun doCall(configure: groovy.lang.Closure<*>): org.gradle.process.ExecResult =
                ops.exec {
                    val spec = configure.clone() as groovy.lang.Closure<*>
                    spec.resolveStrategy = groovy.lang.Closure.DELEGATE_FIRST
                    spec.delegate = this
                    spec.call(this)
                }
        }
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
