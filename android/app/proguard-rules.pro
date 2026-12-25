# The core calls these by name (daemon/crates/denrei-device/src/jni.rs).
-keep class dev.hsbrysk.denrei.core.Native { *; }
-keep interface dev.hsbrysk.denrei.core.Platform { *; }
-keepclassmembers class * implements dev.hsbrysk.denrei.core.Platform {
    byte[] post(byte[], byte[]);
    boolean store(byte[]);
    void event(byte[], byte[], byte[], byte[]);
    void log(byte[]);
    byte[] sign(byte[]);
}
