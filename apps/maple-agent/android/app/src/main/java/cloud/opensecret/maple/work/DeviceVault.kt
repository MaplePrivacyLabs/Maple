package cloud.opensecret.maple.work

import android.app.KeyguardManager
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.security.KeyStore
import java.security.MessageDigest
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.maple_work_mobile.VaultChange
import uniffi.maple_work_mobile.VaultRead
import uniffi.maple_work_mobile.VaultResult
import uniffi.maple_work_mobile.WorkVault

/**
 * One encrypted atomic file per Rust record. Files are never backed up.
 * The account actor and token refresh callbacks can arrive on different
 * threads. Serialize both the file transaction and key creation here.
 */
internal class DeviceVault(context: Context) : WorkVault {
    private val directory = File(context.noBackupFilesDir, "work-v1")
    private val lock = context.getSystemService(KeyguardManager::class.java)
    private val store by lazy { KeyStore.getInstance("AndroidKeyStore").apply { load(null) } }

    private fun key(create: Boolean): SecretKey {
        val alias = "cloud.opensecret.maple.work.v1"
        (store.getKey(alias, null) as SecretKey?)?.let { return it }
        check(create)
        val builder = KeyGenParameterSpec.Builder(
            alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        ).setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
        // Android 14 and earlier can invalidate these keys when a screen
        // lock is removed. Check Keyguard on every supported version.
        if (Build.VERSION.SDK_INT >= 35) builder.setUnlockedDeviceRequired(true)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(builder.build())
            generateKey()
        }
    }

    private fun file(slot: String): AtomicFile {
        check(directory.isDirectory || directory.mkdirs())
        val digest = MessageDigest.getInstance("SHA-256").digest(slot.toByteArray())
        val name = digest.joinToString("") { "%02x".format(it) }
        return AtomicFile(File(directory, name))
    }

    @Synchronized
    override fun read(slot: String): VaultRead {
        return try {
            if (lock.isDeviceLocked) return VaultRead.Locked
            val source = file(slot)
            val encoded = try {
                source.openRead().use { stream ->
                    check(stream.channel.size() in 28L..MAX_RECORD + 28L)
                    stream.readBytes()
                }
            } catch (_: FileNotFoundException) {
                return if (source.baseFile.exists()) VaultRead.Failed else VaultRead.Missing
            }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, encoded, 0, 12))
            cipher.updateAAD(slot.toByteArray())
            VaultRead.Present(cipher.doFinal(encoded, 12, encoded.size - 12))
        } catch (_: Exception) {
            VaultRead.Failed
        }
    }

    @Synchronized
    override fun change(slot: String, operation: VaultChange, value: ByteArray): VaultResult {
        return try {
            if (lock.isDeviceLocked) return VaultResult.LOCKED
            val target = file(slot)
            if (operation == VaultChange.DELETE) {
                target.delete()
                check(!target.baseFile.exists())
            } else {
                check(value.size in 1..MAX_RECORD)
                check(target.baseFile.exists() == (operation == VaultChange.UPDATE))
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.ENCRYPT_MODE, key(true))
                cipher.updateAAD(slot.toByteArray())
                val iv = cipher.iv
                check(iv.size == 12)
                val sealed = cipher.doFinal(value)
                val out = target.startWrite()
                try {
                    out.write(iv)
                    out.write(sealed)
                    out.fd.sync()
                    target.finishWrite(out)
                } catch (error: Exception) {
                    target.failWrite(out)
                    throw error
                }
                // AtomicFile reports some rename errors only to the system
                // log. A receipt or rotation must not be acknowledged early.
                check(target.readFully().contentEquals(iv + sealed))
            }
            VaultResult.DONE
        } catch (_: Exception) {
            VaultResult.FAILED
        } finally {
            value.fill(0)
        }
    }

    private companion object {
        const val MAX_RECORD = 256 * 1024
    }
}
