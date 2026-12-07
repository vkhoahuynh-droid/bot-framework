package com.botframework.manager.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The fine-grained GitHub token, encrypted with an Android Keystore AES-GCM key and kept in
 * app-private preferences. It is never logged, never written in clear, and never shown again
 * in the UI (only whether one is saved).
 */
class SecretStore(ctx: Context) {
    private val prefs = ctx.getSharedPreferences("secrets", Context.MODE_PRIVATE)

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    fun hasToken(): Boolean = prefs.contains(PREF)

    fun token(): String? {
        val stored = prefs.getString(PREF, null) ?: return null
        return try {
            val raw = Base64.decode(stored, Base64.NO_WRAP)
            val iv = raw.copyOfRange(0, 12)
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
            String(c.doFinal(raw, 12, raw.size - 12), Charsets.UTF_8)
        } catch (_: Exception) {
            null // key lost (app data restored elsewhere): the user enters the token again
        }
    }

    fun setToken(token: String) {
        val t = token.trim()
        if (t.isEmpty()) {
            clear(); return
        }
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        val enc = c.iv + c.doFinal(t.toByteArray(Charsets.UTF_8))
        prefs.edit().putString(PREF, Base64.encodeToString(enc, Base64.NO_WRAP)).apply()
    }

    fun clear() {
        prefs.edit().remove(PREF).apply()
    }

    private companion object {
        const val ALIAS = "bot-manager-github-token"
        const val PREF = "github_token"
    }
}
