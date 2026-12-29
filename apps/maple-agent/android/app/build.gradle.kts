plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val generated = file("../../target/android")
val lanes = listOf("local", "relay", "dev")
fun mobileAbis(lane: String) = setOf("arm64-v8a", "x86_64").filter {
    generated.resolve("$lane/jniLibs/$it/libmaple_work_mobile.so").isFile
}
android {
    namespace = "cloud.opensecret.maple.work"
    compileSdk = 36
    buildToolsVersion = "35.0.0"
    ndkVersion = "27.2.12479018"
    defaultConfig {
        minSdk = 28
        targetSdk = 36
        versionCode = 7
        versionName = "0.1.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    flavorDimensions += "deployment"
    productFlavors {
        create("local") {
            dimension = "deployment"
            applicationId = "cloud.opensecret.maple.agent.native_local"
            resValue("string", "app_name", "Work Local")
            ndk.abiFilters.addAll(mobileAbis(name))
        }
        create("relay") {
            dimension = "deployment"
            applicationId = "cloud.opensecret.maple.agent.native_dev_relay"
            resValue("string", "app_name", "Work Relay Test")
            ndk.abiFilters.addAll(mobileAbis(name))
        }
        create("dev") {
            dimension = "deployment"
            applicationId = "cloud.opensecret.maple.agent.dev"
            resValue("string", "app_name", "Maple Work Dev")
            ndk.abiFilters.addAll(mobileAbis(name))
        }
    }
    // Neither the desktop profile nor an Intent can select a server.
    // The Rust archive and generated wrappers are paired by the build script.
    for (lane in lanes) {
        sourceSets.getByName(lane) {
            java.srcDir(generated.resolve("$lane/kotlin"))
            jniLibs.srcDir(generated.resolve("$lane/jniLibs"))
            res.srcDir(generated.resolve("$lane/res"))
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        aidl = true
        compose = true
        buildConfig = true
    }
    buildTypes {
        // Private Dev sideload. Keep the per-developer signing identity
        // and exclude debuggability and Compose test-only activities.
        create("internal") {
            signingConfig = signingConfigs.getByName("debug")
            isDebuggable = false
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "work.pro")
            matchingFallbacks.add("release")
        }
    }
    packaging.resources.excludes += setOf("/META-INF/{AL2.0,LGPL2.1}")
    testOptions.animationsDisabled = true
    bundle.language.enableSplit = false
}
kotlin {
    compilerOptions.jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
}

// There is no production variant. Only Dev has an internal build.
androidComponents.beforeVariants {
    it.enable = it.buildType == "debug" ||
        (it.buildType == "internal" && it.productFlavors.contains("deployment" to "dev"))
}

// JNA ships additional ABIs. Exposing one of them without the corresponding
// Work library gives an installable APK that cannot start.
for (lane in lanes) {
    val name = lane.replaceFirstChar(Char::uppercaseChar)
    tasks.matching { it.name == "pre${name}DebugBuild" || it.name == "pre${name}InternalBuild" }
        .configureEach {
            doFirst {
                check(mobileAbis(lane).isNotEmpty()) { "Run just android-$lane first." }
            }
        }
}

dependencies {
    // The model travels in the APK. No GMS installation or model download.
    implementation("com.google.mlkit:text-recognition:16.0.1")
    implementation("androidx.core:core-ktx:1.16.0")
    implementation(platform("androidx.compose:compose-bom:2025.08.01"))
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.1")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.browser:browser:1.8.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    // Matched to rustls-platform-verifier by cargo metadata, never fetched
    // from a second repository or silently replaced by a default verifier.
    for (lane in lanes) {
        add("${lane}Implementation", files(generated.resolve("$lane/verifier.aar")))
    }
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation(platform("androidx.compose:compose-bom:2025.08.01"))
    androidTestImplementation("androidx.compose.ui:ui-test-junit4")
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    androidTestImplementation("androidx.test.uiautomator:uiautomator:2.3.0")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}
