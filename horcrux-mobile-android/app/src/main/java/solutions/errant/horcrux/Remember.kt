package solutions.errant.horcrux

import android.app.KeyguardManager
import android.content.Context
import android.content.pm.PackageManager
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import java.security.MessageDigest
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * "Remember me": the password is encrypted with an Android Keystore key that needs the
 * fingerprint for every use (AES-GCM, invalidated when fingerprints change), so the stored
 * bytes are useless without a touch on the sensor. Off by default; one key per server+user.
 * Uses the platform BiometricPrompt (Android 9+), no extra library.
 */
@android.annotation.SuppressLint("NewApi") // every use is behind available() (Android 9+)
class Remember(private val ctx: Context) {
    private val p = ctx.getSharedPreferences("horcrux-remember", Context.MODE_PRIVATE)

    /** A fingerprint is set up and strong enough to guard a key. */
    fun available(): Boolean = try { check() } catch (_: Exception) { false }

    private fun check(): Boolean {
        if (Build.VERSION.SDK_INT < 28) return false
        if (!ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_FINGERPRINT)) return false
        return if (Build.VERSION.SDK_INT >= 29) {
            ctx.getSystemService(BiometricManager::class.java)?.canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) == BiometricManager.BIOMETRIC_SUCCESS
        } else (ctx.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager).isDeviceSecure
    }

    fun has(address: String, user: String) = p.contains(alias(address, user))

    fun forget(address: String, user: String) {
        val a = alias(address, user)
        p.edit().remove(a).apply()
        try { KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.deleteEntry(a) } catch (_: Exception) {}
    }

    /** Ask for the fingerprint, then keep [password] encrypted. [done] gets true when it was kept. */
    fun save(host: android.app.Activity, address: String, user: String, password: String, done: (Boolean) -> Unit) {
        val a = alias(address, user)
        val cipher = try {
            Cipher.getInstance(TRANSFORM).apply { init(Cipher.ENCRYPT_MODE, newKey(a)) }
        } catch (_: Exception) { return done(false) }
        prompt(host, host.getString(R.string.remember_confirm_title), host.getString(R.string.remember_confirm_sub), cipher) { c ->
            if (c == null) return@prompt done(false)
            try {
                val ct = c.doFinal(password.toByteArray(Charsets.UTF_8))
                p.edit().putString(a, Base64.encodeToString(c.iv, Base64.NO_WRAP) + ":" + Base64.encodeToString(ct, Base64.NO_WRAP)).apply()
                done(true)
            } catch (_: Exception) { forget(address, user); done(false) }
        }
    }

    /** Ask for the fingerprint, then give the password back (null: cancelled, or the key is gone). */
    fun load(host: android.app.Activity, address: String, user: String, title: String, done: (String?) -> Unit) {
        val a = alias(address, user)
        val (iv, ct) = (p.getString(a, null) ?: return done(null)).split(":").let { Base64.decode(it[0], Base64.NO_WRAP) to Base64.decode(it[1], Base64.NO_WRAP) }
        val cipher = try {
            val key = (KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.getKey(a, null) as? SecretKey) ?: run { forget(address, user); return done(null) }
            Cipher.getInstance(TRANSFORM).apply { init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv)) }
        } catch (_: KeyPermanentlyInvalidatedException) { forget(address, user); return done(null)
        } catch (_: Exception) { forget(address, user); return done(null) }
        prompt(host, title, host.getString(R.string.unlock_sub), cipher) { c ->
            done(c?.let { try { String(it.doFinal(ct), Charsets.UTF_8) } catch (_: Exception) { null } })
        }
    }

    private fun prompt(host: android.app.Activity, title: String, sub: String, cipher: Cipher, done: (Cipher?) -> Unit) {
        val b = BiometricPrompt.Builder(host).setTitle(title).setSubtitle(sub)
            .setNegativeButton(host.getString(R.string.use_password), androidx.core.content.ContextCompat.getMainExecutor(host)) { _, _ -> done(null) }
        if (Build.VERSION.SDK_INT >= 30) b.setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
        b.build().authenticate(BiometricPrompt.CryptoObject(cipher), CancellationSignal(), androidx.core.content.ContextCompat.getMainExecutor(host), object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(r: BiometricPrompt.AuthenticationResult) { done(r.cryptoObject?.cipher) }
            override fun onAuthenticationError(code: Int, msg: CharSequence?) { done(null) }
        })
    }

    private fun newKey(alias: String): SecretKey {
        val spec = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .setUserAuthenticationRequired(true)
            .setInvalidatedByBiometricEnrollment(true)
            .apply { if (Build.VERSION.SDK_INT >= 30) setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG) }
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply { init(spec) }.generateKey()
    }

    private fun alias(address: String, user: String): String =
        "hxc-" + MessageDigest.getInstance("SHA-256").digest("$address\u0000$user".toByteArray()).take(12).joinToString("") { "%02x".format(it) }

    private companion object { const val TRANSFORM = "AES/GCM/NoPadding" }
}
