plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val generated = file("../../target/android")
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
        versionCode = 1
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
        create("dev") {
            dimension = "deployment"
            applicationId = "cloud.opensecret.maple.agent.dev"
            resValue("string", "app_name", "Maple Work Dev")
            ndk.abiFilters.addAll(mobileAbis(name))
        }
    }
    // Neither the desktop profile nor an Intent can select a server.
    // The Rust archive and generated wrappers are paired by the build script.
    for (lane in listOf("local", "dev")) {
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
    packaging.resources.excludes += setOf("/META-INF/{AL2.0,LGPL2.1}")
    testOptions.animationsDisabled = true
    bundle.language.enableSplit = false
}
kotlin {
    compilerOptions.jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
}

// This project makes development APKs only. There is no production variant.
androidComponents.beforeVariants(androidComponents.selector().withBuildType("release")) {
    it.enable = false
}

// JNA ships additional ABIs. Exposing one of them without the corresponding
// Work library gives an installable APK that cannot start.
for (lane in listOf("local", "dev")) {
    tasks.matching { it.name == "pre${lane.replaceFirstChar(Char::uppercaseChar)}DebugBuild" }
        .configureEach {
            doFirst {
                check(mobileAbis(lane).isNotEmpty()) { "Run just android-$lane first." }
            }
        }
}

dependencies {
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
    for (lane in listOf("local", "dev")) {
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
