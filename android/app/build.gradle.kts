import groovy.json.JsonOutput
import groovy.json.JsonSlurper
import java.util.Properties
import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

// Your own values, not in the repository: see README.md.
val local = Properties().apply {
    val file = rootProject.file("local.properties")
    if (file.exists()) file.inputStream().use(::load)
}

/**
 * What a build has for notifications: the gateway's key, and the Firebase project's values from the
 * file its console gives (google-services.json). All are empty without both: the app has no
 * notifications then.
 */
fun notifications(kind: String, application: String): Map<String, String> {
    val key = local.getProperty("denrei.notify.$kind", "")
    val file = local.getProperty("denrei.firebase.$kind", "").takeIf { it.isNotEmpty() && key.isNotEmpty() }
        ?: return listOf("NOTIFY_KEY", "FIREBASE_PROJECT", "FIREBASE_SENDER", "FIREBASE_APP", "FIREBASE_KEY").associateWith { "" }
    val json = JsonSlurper().parse(rootProject.file(file)) as Map<*, *>
    val project = json["project_info"] as Map<*, *>
    val client = (json["client"] as List<*>).map { it as Map<*, *> }.find {
        ((it["client_info"] as Map<*, *>)["android_client_info"] as Map<*, *>?)?.get("package_name") == application
    } ?: error("$file has no app $application")
    return mapOf(
        "NOTIFY_KEY" to key,
        "FIREBASE_PROJECT" to project["project_id"].toString(),
        "FIREBASE_SENDER" to project["project_number"].toString(),
        "FIREBASE_APP" to (client["client_info"] as Map<*, *>)["mobilesdk_app_id"].toString(),
        "FIREBASE_KEY" to ((client["api_key"] as List<*>).first() as Map<*, *>)["current_key"].toString(),
    )
}

val ndk = "29.0.14206865"
val appVersion = "0.2.13"

android {
    namespace = "dev.hsbrysk.denrei"
    compileSdk { version = release(37) { minorApiLevel = 2 } }
    ndkVersion = ndk
    defaultConfig {
        applicationId = "dev.hsbrysk.denrei"
        minSdk = 29
        targetSdk = 36
        versionCode = 3
        versionName = appVersion
        // Said by android/scripts/release.sh, for publish.sh: the plugin's own way finds no repository above android/.
        manifestPlaceholders["commit"] = providers.gradleProperty("denrei.commit").getOrElse("")
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    buildTypes {
        debug {
            applicationIdSuffix = ".debug"
            buildConfigField("String", "GATEWAY", "\"${local.getProperty("denrei.gateway.development", "")}\"")
            for ((name, value) in notifications("development", "dev.hsbrysk.denrei.debug")) buildConfigField("String", name, "\"$value\"")
        }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            vcsInfo.include = false
            // For a phone of one's own, without the release key (android/scripts/install.sh).
            if (providers.gradleProperty("denrei.sign").orNull == "debug") signingConfig = signingConfigs.getByName("debug")
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            buildConfigField("String", "GATEWAY", "\"${local.getProperty("denrei.gateway.production", "")}\"")
            for ((name, value) in notifications("production", "dev.hsbrysk.denrei")) buildConfigField("String", name, "\"$value\"")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    testOptions.unitTests.isIncludeAndroidResources = true
    androidResources { localeFilters += listOf("en", "ja") }
    packaging { resources.excludes += "/META-INF/{AL2.0,LGPL2.1,LICENSE*,NOTICE*,DEPENDENCIES}" }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.material3)
    implementation(libs.compose.icons)
    implementation(libs.activity.compose)
    implementation(libs.lifecycle.compose)
    implementation(libs.lifecycle.process)
    implementation(libs.navigation.compose)
    implementation(libs.biometric)
    implementation(libs.core.ktx)
    implementation(libs.exifinterface)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    implementation(libs.media3.transformer)
    implementation(libs.media3.effect)
    implementation(libs.media3.exoplayer)
    implementation(libs.media3.compose)
    implementation(libs.serialization.json)
    implementation(libs.coroutines.android)
    implementation(libs.zxing.core)
    implementation(libs.commonmark)
    implementation(libs.commonmark.tables)
    implementation(libs.commonmark.strikethrough)
    implementation(libs.highlights)
    implementation(libs.firebase.messaging)
    testImplementation(libs.junit)
    testImplementation(libs.coroutines.test)
    // The screens are drawn on the Mac, without an emulator.
    testImplementation(platform(libs.compose.bom))
    testImplementation(libs.compose.ui.test)
    testImplementation(libs.robolectric)
    testImplementation(libs.roborazzi)
}

// What a release ships is listed in app/gradle.lockfile, which scripts/third-party-notices.py reads.
// After a dependency changes: ./gradlew :app:dependencies --configuration releaseRuntimeClasspath --write-locks
configurations.matching { it.name == "releaseRuntimeClasspath" }.configureEach {
    resolutionStrategy.activateDependencyLocking()
}

/** The core, `denrei-device`, for each ABI. */
abstract class CargoBuild @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:Internal
    abstract val ndk: DirectoryProperty

    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val release: Property<Boolean>

    @get:Input
    abstract val minSdk: Property<Int>

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun build() {
        val host = if (System.getProperty("os.name").startsWith("Mac")) "darwin-x86_64" else "linux-x86_64"
        val bin = ndk.get().dir("toolchains/llvm/prebuilt/$host/bin").asFile
        val target = workspace.get().dir("target/android").asFile
        for (abi in abis.get()) {
            val triple = when (abi) {
                "arm64-v8a" -> "aarch64-linux-android"
                "x86_64" -> "x86_64-linux-android"
                else -> error("no Rust target for $abi")
            }
            exec.exec {
                workingDir(workspace)
                environment(
                    "CARGO_TARGET_${triple.uppercase().replace('-', '_')}_LINKER",
                    "$bin/$triple${minSdk.get()}-clang",
                )
                commandLine(
                    listOf(
                        "cargo", "rustc", "--locked", "-p", "denrei-device", "--lib", "--crate-type", "cdylib",
                        "--target", triple, "--target-dir", target.path,
                    ) + if (release.get()) listOf("--release") else emptyList(),
                )
            }
            val built = target.resolve("$triple/${if (release.get()) "release" else "debug"}/libdenrei_device.so")
            val into = output.get().dir(abi).asFile.apply { mkdirs() }
            built.copyTo(into.resolve(built.name), overwrite = true)
        }
    }
}

/** The core for this machine, which the unit tests load. */
abstract class CargoTestBuild @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:Internal
    abstract val workspace: DirectoryProperty

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun build() {
        val target = workspace.get().dir("target/android").asFile
        exec.exec {
            workingDir(workspace)
            commandLine(
                "cargo", "rustc", "--locked", "-p", "denrei-device", "--lib", "--crate-type", "cdylib", "--features", "jni",
                "--target-dir", target.path,
            )
        }
        val built = target.resolve("debug/${System.mapLibraryName("denrei_device")}")
        built.copyTo(output.get().file(built.name).asFile, overwrite = true)
    }
}

/**
 * The texts of the app, from the iOS app's string catalogs, which are the source for both
 * (`ios/GLOSSARY.md`), and this app's own, whose texts stand in place of theirs.
 */
abstract class StringTable : DefaultTask() {
    /** A later catalog's text wins. */
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val catalogs: ListProperty<RegularFile>

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun write() {
        val table = sortedMapOf<String, Map<String, Any>>()
        for (catalog in catalogs.get()) {
            val strings = (JsonSlurper().parse(catalog.asFile) as Map<*, *>)["strings"] as Map<*, *>
            for ((key, entry) in strings) {
                val texts = sortedMapOf<String, Any>()
                val localizations = (entry as Map<*, *>)["localizations"] as Map<*, *>? ?: emptyMap<Any, Any>()
                for ((language, text) in localizations) {
                    val unit = (text as Map<*, *>)["stringUnit"] as Map<*, *>?
                    val plural = (text["variations"] as Map<*, *>?)?.get("plural") as Map<*, *>?
                    texts[language as String] = unit?.get("value")
                        ?: plural!!.mapValues { ((it.value as Map<*, *>)["stringUnit"] as Map<*, *>)["value"] }
                }
                table[key as String] = table[key].orEmpty() + texts
            }
        }
        output.get().file("strings.json").asFile.writeText(JsonOutput.toJson(table))
    }
}

val repository = rootProject.layout.projectDirectory.dir("..")
val strings = tasks.register<StringTable>("stringTable") {
    catalogs = listOf(
        "ios/DenreiKit/Sources/DenreiKit/Localizable.xcstrings",
        "ios/DenreiShare/Localizable.xcstrings",
        "ios/DenreiWidgets/Localizable.xcstrings",
        "ios/Denrei/Resources/Localizable.xcstrings",
        "android/strings/Android.xcstrings",
    ).map(repository::file)
    output = layout.buildDirectory.dir("generated/strings")
}

val rust = files(
    repository.files("daemon/Cargo.toml", "daemon/Cargo.lock", "mise.toml"),
    listOf("denrei-app", "denrei-device", "denrei-proto", "denrei-rtc").map { repository.dir("daemon/crates/$it") },
    repository.dir("daemon/vendor"),
    repository.dir("protocol"),
)
val cargoTest = tasks.register<CargoTestBuild>("cargoTestBuild") {
    workspace = repository.dir("daemon")
    sources.from(rust)
    output = layout.buildDirectory.dir("generated/cargo/test")
}

androidComponents {
    onVariants { variant ->
        val isRelease = variant.buildType == "release"
        val cargo = tasks.register<CargoBuild>("cargoBuild${variant.name.replaceFirstChar(Char::uppercase)}") {
            workspace = repository.dir("daemon")
            sources.from(rust)
            this.ndk = sdkComponents.ndkDirectory
            release = isRelease
            // A phone, and the emulator on an Apple silicon Mac, take the first.
            abis = if (isRelease) listOf("arm64-v8a", "x86_64") else listOf("arm64-v8a")
            minSdk = variant.minSdk.apiLevel
            output = layout.buildDirectory.dir("generated/cargo/${variant.name}")
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargo, CargoBuild::output)
        variant.sources.assets?.addGeneratedSourceDirectory(strings, StringTable::output)
    }
}

tasks.withType<Test>().configureEach {
    // What a Mac's whole log makes the app show, for scripts/scenarios.py --log.
    maxHeapSize = "2g"
    dependsOn(strings)
    inputs.files(cargoTest).withPropertyName("core").withPathSensitivity(PathSensitivity.RELATIVE)
    systemProperty("java.library.path", layout.buildDirectory.dir("generated/cargo/test").get().asFile.path)
    systemProperty("denrei.strings", layout.buildDirectory.file("generated/strings/strings.json").get().asFile.path)
    systemProperty("denrei.sources", layout.projectDirectory.dir("src/main/kotlin").asFile.path)
    systemProperty("denrei.core", repository.dir("daemon/crates/denrei-app/src").asFile.path)
    // The scenarios both apps play (protocol/scenarios), or those of scripts/scenarios.py.
    val scenarios = System.getenv("DENREI_SCENARIOS") ?: rootProject.file("../protocol/scenarios").canonicalPath
    inputs.dir(scenarios).withPropertyName("scenarios").withPathSensitivity(PathSensitivity.RELATIVE)
    systemProperty("denrei.scenarios", scenarios)
    val written = System.getenv("DENREI_SCENARIOS_OUT")
    // Pictures of the screens (ScreensTest), drawn when asked for.
    val pictures = System.getenv("DENREI_PICTURES")
    outputs.upToDateWhen { written == null && pictures == null }
    outputs.cacheIf { written == null && pictures == null }
}
