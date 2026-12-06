package dev.flint.remote

import dev.flint.remote.net.adb.AdbKey
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.security.KeyFactory
import java.security.Signature
import java.security.interfaces.RSAPublicKey
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import javax.crypto.Cipher
import kotlin.random.Random

/**
 * The fixtures were produced by Google's own `adb` (platform-tools 37): `adb keygen` made the
 * key, and a fake device captured the AUTH signature `adb connect` sent for the token 0x00..0x13
 * and the public key it offered. Matching them byte-for-byte means a real Fire TV will accept us.
 */
class AdbKeyTest {

    @get:Rule
    val tmp = TemporaryFolder()

    private fun fixture(name: String) = javaClass.classLoader!!.getResource(name)!!.readText().trim()

    private val referencePublicKey: RSAPublicKey by lazy {
        val der = Base64.getDecoder().decode(fixture("adb_reference_public_x509.b64"))
        KeyFactory.getInstance("RSA").generatePublic(X509EncodedKeySpec(der)) as RSAPublicKey
    }

    private fun rawPublicOp(key: RSAPublicKey, data: ByteArray): ByteArray {
        val c = Cipher.getInstance("RSA/ECB/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key)
        return c.doFinal(data)
    }

    @Test
    fun publicKeyEncodingMatchesOfficialAdb() {
        val ours = Base64.getEncoder().encodeToString(AdbKey.encodePublicKey(referencePublicKey))
        assertEquals(fixture("adb_reference_pubkey.b64"), ours)
    }

    @Test
    fun signatureLayoutMatchesOfficialAdb() {
        val adbSignature = Base64.getDecoder().decode(fixture("adb_reference_signature.b64"))
        val token = ByteArray(20) { it.toByte() }
        val recovered = rawPublicOp(referencePublicKey, adbSignature)
        // RSA PKCS#1 v1.5 is deterministic: same block + same key = same signature as adb's.
        assertArrayEquals(AdbKey.paddedDigest(token, 256), recovered)
    }

    @Test
    fun signVerifiesAsSha1DigestSignature() {
        val key = AdbKey.generate()
        val token = Random.nextBytes(20)
        val sig = key.sign(token)
        assertEquals(256, sig.size)
        assertArrayEquals(AdbKey.paddedDigest(token, 256), rawPublicOp(key.publicKey, sig))

        // Same check adbd does: RSA_verify(NID_sha1, token) == verify DigestInfo(SHA-1, token).
        val digestInfo = byteArrayOf(
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
        ) + token
        val verifier = Signature.getInstance("NONEwithRSA")
        verifier.initVerify(key.publicKey)
        verifier.update(digestInfo)
        assertTrue(verifier.verify(sig))
    }

    @Test
    fun adbPublicKeyPayloadIsBase64LabelAndNul() {
        val key = AdbKey.generate()
        val payload = String(key.adbPublicKey())
        assertTrue(payload.endsWith(" flint@android\u0000"))
        val decoded = Base64.getDecoder().decode(payload.substringBefore(' '))
        assertEquals(524, decoded.size) // 4 + 4 + 256 + 256 + 4
    }

    @Test
    fun keyIsPersistedAndReloaded() {
        val dir = tmp.newFolder("adb")
        val first = AdbKey.loadOrCreate(dir)
        val second = AdbKey.loadOrCreate(dir)
        assertEquals(first.publicKey.modulus, second.publicKey.modulus)
        val token = Random.nextBytes(20)
        assertArrayEquals(first.sign(token), second.sign(token))
    }
}
