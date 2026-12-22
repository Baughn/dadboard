package info.brage.dadboard.core

import org.json.JSONObject
import java.io.ByteArrayInputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.PublicKey
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import java.util.zip.ZipInputStream

data class BundleManifest(
    val version: String,
    val manifestSeq: Long,
    val minShellVersion: Int,
    val createdAtEpoch: Long,
    val files: Map<String, String>
)

data class VerifiedBundle(
    val manifest: BundleManifest,
    val files: Map<String, ByteArray>
)

object BundleVerifier {
    fun loadSpkiPublicKey(spkiBase64: String): PublicKey {
        val der = Base64.getDecoder().decode(spkiBase64.trim())
        val kf = KeyFactory.getInstance("EC")
        return kf.generatePublic(X509EncodedKeySpec(der))
    }

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val sb = StringBuilder(digest.size * 2)
        for (b in digest) {
            sb.append(String.format("%02x", b))
        }
        return sb.toString()
    }

    fun validateBundlePath(path: String) {
        require(path.isNotEmpty() && !path.startsWith("/") && !path.startsWith("\\")) {
            "Invalid bundle path (empty or absolute): $path"
        }
        require(!path.contains('\\') && !path.contains('\u0000')) {
            "Invalid bundle path (backslash or NUL): $path"
        }
        for (segment in path.split('/')) {
            require(segment.isNotEmpty() && segment != "." && segment != "..") {
                "Invalid bundle path segment in: $path"
            }
        }
    }

    /**
     * Verifies a signed Dadboard web bundle:
     * 1. SHA256withECDSA (ASN.1 DER) signature over exact UTF-8 bytes of [manifestJson].
     * 2. Strict monotonic [BundleManifest.manifestSeq] > [currentSeq].
     * 3. [BundleManifest.minShellVersion] <= [shellVersion].
     * 4. Safe zip paths, exact 1-to-1 file set match, and per-file SHA-256 verification.
     */
    fun verify(
        manifestJson: String,
        manifestSigBase64: String,
        zipBytes: ByteArray,
        publicKey: PublicKey,
        currentSeq: Long,
        shellVersion: Int
    ): VerifiedBundle {
        val sigBytes = Base64.getDecoder().decode(manifestSigBase64.trim())
        val sig = Signature.getInstance("SHA256withECDSA")
        sig.initVerify(publicKey)
        sig.update(manifestJson.toByteArray(StandardCharsets.UTF_8))
        require(sig.verify(sigBytes)) { "ECDSA signature verification failed" }

        val obj = JSONObject(manifestJson)
        val version = obj.getString("version")
        val manifestSeq = obj.getLong("manifest_seq")
        val minShellVersion = obj.getInt("min_shell_version")
        val createdAtEpoch = obj.getLong("created_at_epoch")
        val filesObj = obj.getJSONObject("files")

        require(manifestSeq > currentSeq) {
            "manifest_seq $manifestSeq is not strictly greater than currentSeq $currentSeq"
        }
        require(minShellVersion <= shellVersion) {
            "Bundle requires min_shell_version $minShellVersion, shell is $shellVersion"
        }

        val expectedFiles = LinkedHashMap<String, String>()
        val keys = filesObj.keys()
        while (keys.hasNext()) {
            val k = keys.next()
            validateBundlePath(k)
            expectedFiles[k] = filesObj.getString(k)
        }
        require(expectedFiles.isNotEmpty()) { "Manifest declares zero files" }

        val extracted = LinkedHashMap<String, ByteArray>()
        ZipInputStream(ByteArrayInputStream(zipBytes)).use { zis ->
            var entry = zis.nextEntry
            while (entry != null) {
                if (!entry.isDirectory) {
                    val name = entry.name
                    validateBundlePath(name)
                    require(!extracted.containsKey(name)) { "Duplicate zip entry: $name" }
                    val expectedHash = expectedFiles[name]
                        ?: throw IllegalArgumentException("Unlisted file in zip: $name")
                    val content = zis.readBytes()
                    val actualHash = sha256Hex(content)
                    require(actualHash == expectedHash) {
                        "SHA-256 mismatch for $name: expected $expectedHash, got $actualHash"
                    }
                    extracted[name] = content
                }
                zis.closeEntry()
                entry = zis.nextEntry
            }
        }

        require(extracted.size == expectedFiles.size) {
            "Missing files from zip: expected ${expectedFiles.size}, extracted ${extracted.size}"
        }

        return VerifiedBundle(
            manifest = BundleManifest(version, manifestSeq, minShellVersion, createdAtEpoch, expectedFiles),
            files = extracted
        )
    }

    /**
     * Crash-safe installation into [targetSlotDir]:
     * writes to a temp sibling directory, fsyncs every file, verifies post-write SHA-256,
     * and atomically swaps into place.
     */
    fun installAtomically(verified: VerifiedBundle, targetSlotDir: File) {
        val parent = targetSlotDir.parentFile ?: error("targetSlotDir must have a parent")
        parent.mkdirs()
        val staging = File(parent, "${targetSlotDir.name}.staging.${System.nanoTime()}")
        try {
            staging.mkdirs()
            for ((relPath, bytes) in verified.files) {
                validateBundlePath(relPath)
                val outFile = File(staging, relPath)
                outFile.parentFile?.mkdirs()
                FileOutputStream(outFile).use { fos ->
                    fos.write(bytes)
                    fos.flush()
                    fos.fd.sync()
                }
                // Post-write integrity check
                val onDiskHash = sha256Hex(outFile.readBytes())
                val expectedHash = verified.manifest.files[relPath]
                require(onDiskHash == expectedHash) { "Post-write SHA-256 mismatch for $relPath" }
            }
            if (targetSlotDir.exists()) {
                targetSlotDir.deleteRecursively()
            }
            Files.move(
                staging.toPath(),
                targetSlotDir.toPath(),
                StandardCopyOption.REPLACE_EXISTING
            )
        } finally {
            if (staging.exists()) {
                staging.deleteRecursively()
            }
        }
    }
}
