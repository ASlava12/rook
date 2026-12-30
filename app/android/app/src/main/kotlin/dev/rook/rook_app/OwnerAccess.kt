package dev.rook.rook_app

import android.app.Activity
import android.app.KeyguardManager
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

// Only accessed on the Activity main thread. Match the entire method-channel
// payload, including destination, registration, ticket, epoch and decision.
internal class DecisionPermit(private val clock: () -> Long = { android.os.SystemClock.elapsedRealtime() }) {
    private var pending: Map<*, *>? = null
    private var issued = 0L

    fun clear() { pending = null }
    fun issue(args: Map<*, *>) {
        pending = args.toMap()
        issued = clock()
    }
    fun consume(args: Map<*, *>): (() -> Boolean)? {
        val expected = pending ?: return null
        clear()
        val start = issued
        val valid = { clock() - start in 0L until 30_000L }
        return if (expected == args && valid()) valid else null
    }

    companion object {
        fun decision(args: Map<*, *>): Boolean {
            val body = org.json.JSONObject(args["body"] as String)
            if (body.getString("op") != "decide") return false
            require(body.get("allow_once") is Boolean)
            for (field in listOf("session","epoch","ticket","id")) {
                require((body.get(field) as String).isNotBlank())
            }
            return true
        }
    }
}

internal class OwnerAccess(private val activity: Activity) {
    private val guard = activity.getSystemService(KeyguardManager::class.java)
    private var prompt: CancellationSignal? = null
    @Volatile private var session: Any? = null

    fun current(): Any? = session?.takeIf { guard.isDeviceSecure && !guard.isDeviceLocked }

    val permit = DecisionPermit()

    fun lock() {
        permit.clear()
        session = null
    }

    fun destroy() {
        lock()
        prompt?.cancel()
        prompt = null
    }

    @Suppress("DEPRECATION")
    fun authenticate(result: MethodChannel.Result, decision: Map<*, *>? = null) {
        if (!guard.isDeviceSecure) {
            result.error("no_lock", "Настройте PIN, пароль или графический ключ в настройках Android.", null)
            return
        }
        if (prompt != null) {
            result.success(false)
            return
        }
        permit.clear()
        val signal = CancellationSignal()
        prompt = signal
        try {
            val builder = BiometricPrompt.Builder(activity)
            if (decision == null) {
                builder.setTitle("Открыть Rook").setSubtitle("Доступ к компьютерам и истории задач")
            } else {
                val allow = org.json.JSONObject(decision["body"] as String).getBoolean("allow_once")
                builder.setTitle(if (allow) "Разрешить действие Rook" else "Отклонить действие Rook")
                    .setSubtitle("Только для выбранного запроса на компьютере")
                    .setConfirmationRequired(true)
            }
            if (Build.VERSION.SDK_INT >= 30) {
                builder.setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL)
            } else {
                builder.setDeviceCredentialAllowed(true)
            }
            builder.build().authenticate(signal, activity.mainExecutor,
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(auth: BiometricPrompt.AuthenticationResult) {
                        if (prompt !== signal) return
                        prompt = null
                        if (guard.isDeviceLocked || !guard.isDeviceSecure || activity.isFinishing || activity.isDestroyed) {
                            lock()
                            result.success(false)
                            return
                        }
                        session = Any()
                        if (decision != null) permit.issue(decision)
                        result.success(true)
                    }
                    override fun onAuthenticationError(code: Int, message: CharSequence) {
                        if (prompt !== signal) return
                        prompt = null
                        result.error("auth", message.toString(), null)
                    }
                })
        } catch (_: Exception) {
            prompt = null
            result.error("auth", "Не удалось открыть системное подтверждение.", null)
        }
    }
}

// One writer per process. Never replace a missing key while encrypted history exists.
internal object PhoneHistory : EncryptedRecord("rook.history.v1")
internal object AlertHistory : EncryptedRecord("rook.alerts.v1")

internal open class EncryptedRecord(private val alias: String) {
    private val nonceSize = 12

    private fun key(create: Boolean): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val existing = store.getKey(alias, null)
        if (existing != null) return existing as SecretKey
        check(create)
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256).build())
        return generator.generateKey()
    }

    @Synchronized fun access(folder: File, data: String?): String? {
        val file = AtomicFile(File(folder, "hosts.v1"))
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        if (data == null) {
            if (!file.baseFile.exists()) return null
            val bytes = file.readFully()
            require(bytes.size >= nonceSize + 16)
            cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, bytes, 0, nonceSize))
            return cipher.doFinal(bytes, nonceSize, bytes.size - nonceSize).decodeToString()
        }
        cipher.init(Cipher.ENCRYPT_MODE, key(!file.baseFile.exists()))
        val nonce = cipher.iv
        require(nonce.size == nonceSize)
        val bytes = cipher.doFinal(data.toByteArray())
        val stream = file.startWrite()
        try {
            stream.write(nonce)
            stream.write(bytes)
            file.finishWrite(stream)
        } catch (e: Exception) {
            file.failWrite(stream)
            throw e
        }
        return null
    }
}
