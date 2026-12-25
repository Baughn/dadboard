package info.brage.dadboard.core

import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.StandardCopyOption

/**
 * Two-phase board JSON cache:
 * - [stage] holds incoming JSON in memory only; [lastGoodFile] on flash is untouched.
 * - [ackDataRender] commits to [lastGoodFile] (fsync + atomic rename) ONLY when the WebView
 *   confirms clean render with a matching content hash.
 */
class DataCache(private val lastGoodFile: File) {
    private var stagedJson: String? = null
    private var stagedHash: String? = null

    fun stage(rawJson: String, contentHash: String) {
        stagedJson = rawJson
        stagedHash = contentHash
    }

    fun ackDataRender(hash: String): Boolean {
        val expectedHash = stagedHash ?: return false
        val json = stagedJson ?: return false
        if (hash != expectedHash) return false

        lastGoodFile.parentFile?.mkdirs()
        val tmp = File(lastGoodFile.parentFile, "${lastGoodFile.name}.tmp")
        FileOutputStream(tmp).use { fos ->
            fos.write(json.toByteArray(StandardCharsets.UTF_8))
            fos.flush()
            fos.fd.sync()
        }
        Files.move(
            tmp.toPath(),
            lastGoodFile.toPath(),
            StandardCopyOption.REPLACE_EXISTING,
            StandardCopyOption.ATOMIC_MOVE
        )
        stagedJson = null
        stagedHash = null
        return true
    }

    fun readLastGood(): String? {
        if (!lastGoodFile.exists()) return null
        return try {
            lastGoodFile.readText(StandardCharsets.UTF_8)
        } catch (_: Exception) {
            null
        }
    }

    fun readStagedOrLastGood(): String? = stagedJson ?: readLastGood()
}
