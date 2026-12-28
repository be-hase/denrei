package dev.hsbrysk.denrei.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.math.BigInteger
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPrivateKey
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val STORE = "AndroidKeyStore"

/**
 * Files of the app's own, encrypted with a key that stays in the Android Keystore, and out of
 * every backup.
 */
class Vault(context: Context) : Safe {
    private val directory = File(context.noBackupFilesDir, "vault").apply { mkdirs() }

    private val key: SecretKey by lazy {
        val store = KeyStore.getInstance(STORE).apply { load(null) }
        store.getKey(ALIAS, null) as SecretKey? ?: KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE).run {
            init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            generateKey()
        }
    }

    /** Null when there is no such file. Throws when it can't be read. */
    override fun read(name: String): ByteArray? {
        val file = File(directory, name)
        if (!file.exists() && !File(directory, "$name.bak").exists()) return null
        val sealed = AtomicFile(file).readFully()
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed, 0, IV))
        cipher.updateAAD(name.toByteArray())
        return cipher.doFinal(sealed, IV, sealed.size - IV)
    }

    /** Throws when it can't be written; the file is then as it was. */
    override fun write(name: String, data: ByteArray) {
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        cipher.updateAAD(name.toByteArray())
        val sealed = cipher.iv + cipher.doFinal(data)
        val file = AtomicFile(File(directory, name))
        val out = file.startWrite()
        try {
            out.write(sealed)
            file.finishWrite(out)
        } catch (e: Throwable) {
            file.failWrite(out)
            throw e
        }
    }

    private companion object {
        const val ALIAS = "denrei.vault"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV = 12
    }
}

/**
 * The device's keys (docs/spec/06-security.md): the signing key can't leave the Android
 * Keystore; the box key, which opens what a Mac seals to this device, and the one for
 * notifications are in the vault.
 */
class DeviceKeys private constructor(
    private val sign: PrivateKey,
    /** Uncompressed SEC1. */
    val signKey: ByteArray,
    val boxSecret: ByteArray,
    /** Opens notifications. */
    val notifySecret: ByteArray,
) {
    fun sign(message: ByteArray): ByteArray = Signature.getInstance("SHA256withECDSA").run {
        initSign(sign)
        update(message)
        sign()
    }

    companion object {
        private const val ALIAS = "denrei.sign"
        private const val BOX = "box-key"
        private const val NOTIFY = "notify-key"

        fun load(vault: Vault): DeviceKeys {
            val store = KeyStore.getInstance(STORE).apply { load(null) }
            if (!store.containsAlias(ALIAS)) {
                KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE).run {
                    initialize(
                        KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
                            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                            .setDigests(KeyProperties.DIGEST_SHA256)
                            .build(),
                    )
                    generateKeyPair()
                }
            }
            val public = (store.getCertificate(ALIAS).publicKey as ECPublicKey).w
            fun secret(name: String) = vault.read(name) ?: newSecret().also { vault.write(name, it) }
            return DeviceKeys(
                store.getKey(ALIAS, null) as PrivateKey,
                byteArrayOf(4) + fixed(public.affineX) + fixed(public.affineY),
                secret(BOX),
                secret(NOTIFY),
            )
        }

        private fun newSecret(): ByteArray {
            val pair = KeyPairGenerator.getInstance("EC").run {
                initialize(ECGenParameterSpec("secp256r1"))
                generateKeyPair()
            }
            return fixed((pair.private as ECPrivateKey).s)
        }

        /** A coordinate or scalar as 32 bytes. */
        fun fixed(n: BigInteger): ByteArray {
            val bytes = n.toByteArray()
            val from = maxOf(0, bytes.size - 32)
            return ByteArray(32 - (bytes.size - from)) + bytes.copyOfRange(from, bytes.size)
        }
    }
}
