# Names used by the native trust initializer and its platform verifier.
-keep class cloud.opensecret.maple.work.WorkApplication { native <methods>; }
-keep class org.rustls.platformverifier.** { *; }

# JNA looks up the UniFFI functions, callbacks and struct fields by name.
-keep class com.sun.jna.** { *; }
-keep class uniffi.maple_work_mobile.** { *; }

# JNA's desktop-only Native.AWT helpers have no call sites on Android.
-dontwarn java.awt.Component
-dontwarn java.awt.GraphicsEnvironment
-dontwarn java.awt.HeadlessException
-dontwarn java.awt.Window
