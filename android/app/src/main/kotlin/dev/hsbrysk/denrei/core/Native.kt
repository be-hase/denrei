package dev.hsbrysk.denrei.core

/** The cores in Rust, `denrei-device` and `denrei-app` (`daemon/crates/denrei-device/src/jni.rs`). Text is UTF-8. */
internal object Native {
    init {
        System.loadLibrary("denrei_device")
    }

    @JvmStatic
    external fun create(platform: Platform, setup: ByteArray): Long

    /** Runs a command. Throws for one that can't be read, which is this app's mistake. */
    @JvmStatic
    external fun call(device: Long, command: ByteArray): ByteArray

    /** The sessions of one Mac ([SessionCore]). */
    @JvmStatic
    external fun open(): Long

    /** They go. Once, after their last [tell]. */
    @JvmStatic
    external fun close(sessions: Long)

    /** What the Mac said or the user did, and what changed with it. Throws for what can't be read. */
    @JvmStatic
    external fun tell(sessions: Long, call: ByteArray): ByteArray

    /** What a text of the Mac's says to the user, by what its detail says; null as JSON for one not known. */
    @JvmStatic
    external fun text(detail: ByteArray): ByteArray
}

/**
 * What the core asks of the app, from its own threads. It holds locks meanwhile: nothing here
 * may call the core.
 */
internal interface Platform {
    /** Answers with JSON: `{"status", "retry_after", "body"}`, or `{"error"}`. */
    fun post(url: ByteArray, body: ByteArray): ByteArray

    /** Stores a Mac whose details changed; false if it couldn't be. */
    fun store(host: ByteArray): Boolean

    /** [link]: the number of the link it comes from, in digits; 0 for none. */
    fun event(link: ByteArray, host: ByteArray, kind: ByteArray, json: ByteArray)

    fun log(line: ByteArray)

    /** Signs with the device's key: ECDSA with SHA-256, in DER. */
    fun sign(message: ByteArray): ByteArray?
}
