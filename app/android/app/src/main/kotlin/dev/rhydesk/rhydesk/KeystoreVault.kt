package dev.rhydesk.rhydesk

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.Key
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.spec.GCMParameterSpec

/**
 * The Android key store seal for the rhYdesk identity vault (task rd27,
 * design section 03: "Keep private material in the OS key store or a locally
 * encrypted vault").
 *
 * The Rust side (crates/rhydesk-ffi) calls [encrypt] and [decrypt] through
 * JNI; the vault bytes never reach Dart. The wrapping key is a non-exportable
 * AES-256-GCM key in the Android key store: it is generated once, never leaves
 * the secure store, and the sealed blob is version byte + 12-byte IV +
 * ciphertext + GCM tag.
 *
 * A failure throws: the Rust side surfaces it as a secure-storage error and
 * the app names the next action instead of regenerating the identity.
 */
object KeystoreVault {
    private const val KEY_ALIAS = "rhydesk-vault-key"
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val GCM_TAG_BITS = 128
    private const val IV_LENGTH = 12
    private const val FORMAT_VERSION: Byte = 1

    /** Seal the vault bytes; throws when the key store cannot be reached. */
    @JvmStatic
    fun encrypt(plaintext: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val ciphertext = cipher.doFinal(plaintext)
        val sealed = ByteArray(1 + IV_LENGTH + ciphertext.size)
        sealed[0] = FORMAT_VERSION
        System.arraycopy(cipher.iv, 0, sealed, 1, IV_LENGTH)
        System.arraycopy(ciphertext, 0, sealed, 1 + IV_LENGTH, ciphertext.size)
        return sealed
    }

    /** Unseal the vault bytes; throws when the key or the blob is wrong. */
    @JvmStatic
    fun decrypt(sealed: ByteArray): ByteArray {
        if (sealed.isEmpty() || sealed[0] != FORMAT_VERSION
            || sealed.size < 1 + IV_LENGTH + 16
        ) {
            throw IllegalArgumentException("the vault blob is not a rhYdesk sealed vault")
        }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        val spec = GCMParameterSpec(GCM_TAG_BITS, sealed, 1, IV_LENGTH)
        cipher.init(Cipher.DECRYPT_MODE, key(), spec)
        return cipher.doFinal(sealed, 1 + IV_LENGTH, sealed.size - 1 - IV_LENGTH)
    }

    /** The non-exportable wrapping key, generated once on first use. */
    private fun key(): Key {
        val store = KeyStore.getInstance(ANDROID_KEYSTORE)
        store.load(null)
        store.getKey(KEY_ALIAS, null)?.let { return it }
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(false)
            .build()
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        generator.init(spec)
        return generator.generateKey()
    }
}