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
 * The fine-grained GitHub tokens, encrypted with an Android Keystore AES-GCM key and kept in
 * app-private preferences: the main manager token, and an optional diagnostics token used only
 * for bundle uploads to the diagnostics repo. They are never logged, never written in clear,
 * and never shown again in the UI (only whether one is saved).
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
    fun token(): String? = read(PREF)
    fun setToken(token: String) = write(PREF, token)
    fun clear() = remove(PREF)

    /** Optional diagnostics token (Contents write on the diagnostics repo only). */
    fun hasDiagnosticsToken(): Boolean = prefs.contains(PREF_DIAGNOSTICS)
    fun diagnosticsToken(): String? = read(PREF_DIAGNOSTICS)
    fun setDiagnosticsToken(token: String) = write(PREF_DIAGNOSTICS, token)
    fun clearDiagnosticsToken() = remove(PREF_DIAGNOSTICS)

    /** Every saved token, for scrubbing logs, bundles and issue text. */
    fun allTokens(): List<String> = listOfNotNull(token(), diagnosticsToken())

    private fun read(pref: String): String? {
        val stored = prefs.getString(pref, null) ?: return null
        return try {
            val raw = Base64.decode(stored, Base64.NO_WRAP)
            val iv = raw.copyOfRange(0, 12)
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
            String(c.doFinal(raw, 12, raw.size - 12), Charsets.UTF_8).takeIf { it.isNotBlank() }
        } catch (_: Exception) {
            null // key lost (app data restored elsewhere): the user enters the token again
        }
    }

    private fun write(pref: String, token: String) {
        val t = token.trim()
        if (t.isEmpty()) {
            remove(pref); return
        }
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        val enc = c.iv + c.doFinal(t.toByteArray(Charsets.UTF_8))
        prefs.edit().putString(pref, Base64.encodeToString(enc, Base64.NO_WRAP)).apply()
    }

    private fun remove(pref: String) {
        prefs.edit().remove(pref).apply()
    }

    private companion object {
        const val ALIAS = "bot-manager-github-token"
        const val PREF = "github_token"
        const val PREF_DIAGNOSTICS = "github_diagnostics_token"
    }
}
