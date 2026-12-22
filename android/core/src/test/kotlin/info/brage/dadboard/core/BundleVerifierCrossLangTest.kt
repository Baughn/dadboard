package info.brage.dadboard.core

import org.junit.jupiter.api.Assertions.*
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.charset.StandardCharsets
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

class BundleVerifierCrossLangTest {

    private fun vectorDir(): File {
        // Gradle runs :core tests with cwd = android/core
        val candidates = listOf(
            File("../../shared/test-vectors/signed-bundle"),
            File("../shared/test-vectors/signed-bundle"),
            File("shared/test-vectors/signed-bundle")
        )
        return candidates.firstOrNull { it.exists() }
            ?: error("Cross-language test vector not found; run `cargo test` in server/ first.")
    }

    @Test
    fun verifiesRustSignedBundleVectorEndToEnd(@TempDir tmp: File) {
        val dir = vectorDir()
        val pubKey = BundleVerifier.loadSpkiPublicKey(File(dir, "public_key_spki.b64").readText())
        val manifestJson = File(dir, "manifest.json").readText(StandardCharsets.UTF_8)
        val sigB64 = File(dir, "manifest.sig.b64").readText().trim()
        val zipBytes = File(dir, "bundle.zip").readBytes()

        val verified = BundleVerifier.verify(
            manifestJson = manifestJson,
            manifestSigBase64 = sigB64,
            zipBytes = zipBytes,
            publicKey = pubKey,
            currentSeq = 41L,
            shellVersion = 1
        )
        assertEquals("v42", verified.manifest.version)
        assertEquals(42L, verified.manifest.manifestSeq)
        assertEquals(3, verified.files.size)
        assertTrue(String(verified.files["index.html"]!!).contains("Hei pappa!"))

        // Atomic installation + post-write hash verification
        val slotA = File(tmp, "slot_a")
        BundleVerifier.installAtomically(verified, slotA)
        assertTrue(File(slotA, "index.html").exists())
        assertTrue(File(slotA, "assets/theme.css").exists())

        // Replay / downgrade MUST fail
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, zipBytes, pubKey, currentSeq = 42L, shellVersion = 1)
        }
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, zipBytes, pubKey, currentSeq = 99L, shellVersion = 1)
        }

        // Incompatible older shell MUST fail
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, zipBytes, pubKey, currentSeq = 0L, shellVersion = 0)
        }

        // Tampered manifest byte MUST fail ECDSA check
        val tamperedManifest = manifestJson.replace("v42", "v43")
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(tamperedManifest, sigB64, zipBytes, pubKey, currentSeq = 0L, shellVersion = 1)
        }

        // Tampered zip contents MUST fail per-file SHA-256 check
        val tamperedZip = repackZip(verified.files + ("app.js" to "evil()".toByteArray()))
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, tamperedZip, pubKey, currentSeq = 0L, shellVersion = 1)
        }

        // Unlisted extra file in zip MUST fail
        val extraZip = repackZip(verified.files + ("extra.js" to "1".toByteArray()))
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, extraZip, pubKey, currentSeq = 0L, shellVersion = 1)
        }

        // Missing file from zip MUST fail
        val fewerZip = repackZip(verified.files - "app.js")
        assertThrows(IllegalArgumentException::class.java) {
            BundleVerifier.verify(manifestJson, sigB64, fewerZip, pubKey, currentSeq = 0L, shellVersion = 1)
        }
    }

    @Test
    fun rejectsZipPathTraversal() {
        for (bad in listOf("../evil.js", "a/../b.js", "/etc/passwd", "a\\b.js", "", "a//b.js")) {
            assertThrows(IllegalArgumentException::class.java) {
                BundleVerifier.validateBundlePath(bad)
            }
        }
        BundleVerifier.validateBundlePath("assets/style.css")
    }

    private fun repackZip(files: Map<String, ByteArray>): ByteArray {
        val baos = ByteArrayOutputStream()
        ZipOutputStream(baos).use { zos ->
            for ((k, v) in files) {
                zos.putNextEntry(ZipEntry(k))
                zos.write(v)
                zos.closeEntry()
            }
        }
        return baos.toByteArray()
    }
}
