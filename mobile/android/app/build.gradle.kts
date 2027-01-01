plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

val mobileAbis = listOf("arm64-v8a", "x86_64")

// The desktop developer's existing signing files live outside the checkout.
// Never combine a partial CI/environment configuration with local credentials.
val signingEnv = listOf(
    "ANDROID_KEYSTORE_PATH", "ANDROID_KEYSTORE_PASSWORD", "ANDROID_KEY_ALIAS", "ANDROID_KEY_PASSWORD",
).associateWith { System.getenv(it)?.takeIf(String::isNotBlank) }
val keyDirectory = File(System.getProperty("user.home"), ".waku-keys")
val localStore = keyDirectory.resolve("waku-mobile-release.keystore")
val localInfo = keyDirectory.resolve("keystore-info.txt")
val localSigning = System.getenv("CI").isNullOrBlank() &&
    signingEnv.values.all { it == null } && (localStore.exists() || localInfo.exists())
val localFields = if (localSigning && localInfo.isFile) localInfo.readLines() else emptyList()
fun signingField(name: String): String? = localFields
    .firstOrNull { it.startsWith("$name:") }?.substringAfter(':')?.trim()?.takeIf(String::isNotBlank)

val keystoreFilePath = if (localSigning) localStore.absolutePath else signingEnv["ANDROID_KEYSTORE_PATH"]
val keystorePassword = if (localSigning) signingField("Store/Key Password") else signingEnv["ANDROID_KEYSTORE_PASSWORD"]
val releaseKeyAlias = if (localSigning) signingField("Key Alias") else signingEnv["ANDROID_KEY_ALIAS"]
val releaseKeyPassword = if (localSigning) keystorePassword else signingEnv["ANDROID_KEY_PASSWORD"]
val hasReleaseSigning = !keystoreFilePath.isNullOrBlank() && file(keystoreFilePath).isFile &&
    !keystorePassword.isNullOrBlank() && !releaseKeyAlias.isNullOrBlank() && !releaseKeyPassword.isNullOrBlank()
check(hasReleaseSigning || (!localSigning && signingEnv.values.all { it == null })) {
    "Incomplete Android signing configuration. Check the four ANDROID_KEY* variables or ~/.waku-keys."
}

android {
    namespace = "com.waku.mobile"
    compileSdk = 35
    buildToolsVersion = "35.0.0"

    defaultConfig {
        applicationId = "com.waku.mobile"
        minSdk = 26
        targetSdk = 35
        versionCode = 4
        versionName = "0.1.77"

        ndk {
            abiFilters += mobileAbis
        }
    }

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = file(keystoreFilePath!!)
                storePassword = keystorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
        }
        debug {
            isMinifyEnabled = false
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            } else {
                // PRs and unconfigured contributors must never create a
                // differently signed APK for the production package name.
                applicationIdSuffix = ".debug"
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    testOptions.unitTests.isIncludeAndroidResources = true

    packaging {
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
        }
    }
}

val verifyMobileCore by tasks.registering {
    val libraries = mobileAbis.map { layout.projectDirectory.file("src/main/jniLibs/$it/libwaku_mobile_core.so") }
    doLast {
        check(libraries.all { it.asFile.isFile && it.asFile.length() > 0 }) {
            "Missing Android libraries. Run scripts/build-rust.ps1 or scripts/build-rust.sh before assembling an APK."
        }
    }
}

tasks.matching { it.name == "mergeDebugNativeLibs" || it.name == "mergeReleaseNativeLibs" }.configureEach {
    dependsOn(verifyMobileCore)
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.fragment.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.activity.compose)

    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.graphics)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.material.icons.extended)
    implementation(libs.androidx.navigation.compose)
    debugImplementation(libs.androidx.compose.ui.tooling)

    implementation(libs.kotlinx.coroutines.android)

    // CameraX + ZXing QR scanning for narel-pair://v1
    implementation(libs.androidx.camera.core)
    implementation(libs.androidx.camera.camera2)
    implementation(libs.androidx.camera.lifecycle)
    implementation(libs.androidx.camera.view)
    implementation(libs.zxing.core)

    // BiometricPrompt lock
    implementation(libs.androidx.biometric)

    // JNA AAR required by UniFFI Kotlin bindings on Android
    implementation("net.java.dev.jna:jna:5.14.0@aar")

    // Termux terminal emulator and renderer via JitPack
    implementation(libs.termux.terminal.view)
    implementation(libs.termux.terminal.emulator)

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.robolectric:robolectric:4.14.1")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.9.0")
    testImplementation("androidx.compose.ui:ui-test-junit4")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}
