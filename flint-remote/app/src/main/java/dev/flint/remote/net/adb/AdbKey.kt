package dev.flint.remote.net.adb

import java.io.File
import java.math.BigInteger
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.interfaces.RSAPublicKey
import java.security.spec.PKCS8EncodedKeySpec
import java.security.spec.RSAKeyGenParameterSpec
import java.security.spec.X509EncodedKeySpec
import java.util.Base64
import javax.crypto.Cipher

/**
 * The RSA key this phone uses to identify itself to ADB on the TV. The TV asks once
 * ("Allow USB debugging?") and remembers the key if you tick "Always allow".
 */
class AdbKey(val keyPair: KeyPair, private val label: String = "flint@android") {

    private val modulusBytes: Int = (publicKey.modulus.bitLength() + 7) / 8

    val publicKey: RSAPublicKey get() = keyPair.public as RSAPublicKey

    /**
     * Signs the 20-byte AUTH token. adbd verifies it with `RSA_verify(NID_sha1, ...)`, i.e. the
     * token is treated as a SHA-1 digest: PKCS#1 v1.5 type-1 padding + SHA-1 DigestInfo + token.
     * The padding is built by hand and a raw RSA operation applied, which works on every
     * Android crypto provider.
     */
    fun sign(token: ByteArray): ByteArray {
        val cipher = Cipher.getInstance("RSA/ECB/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, keyPair.private)
        return cipher.doFinal(paddedDigest(token, modulusBytes))
    }

    /** The public key in adb's format: base64(mincrypt RSAPublicKey) + " label" + NUL. */
    fun adbPublicKey(): ByteArray {
        val encoded = Base64.getEncoder().encodeToString(encodePublicKey(publicKey))
        return "$encoded $label\u0000".toByteArray(Charsets.UTF_8)
    }

    companion object {
        private const val KEY_BITS = 2048

        /** DER prefix of a SHA-1 DigestInfo (RFC 8017 §9.2). */
        private val SHA1_DIGEST_INFO = byteArrayOf(
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
        )

        /** `00 01 FF..FF 00 || DigestInfo(SHA-1) || token`, the block that gets RSA-signed. */
        internal fun paddedDigest(token: ByteArray, modulusBytes: Int): ByteArray {
            val block = ByteArray(modulusBytes)
            val tLen = SHA1_DIGEST_INFO.size + token.size
            require(modulusBytes >= tLen + 11) { "Key too small" }
            block[0] = 0x00
            block[1] = 0x01
            val padEnd = modulusBytes - tLen - 1
            for (i in 2 until padEnd) block[i] = 0xff.toByte()
            block[padEnd] = 0x00
            System.arraycopy(SHA1_DIGEST_INFO, 0, block, padEnd + 1, SHA1_DIGEST_INFO.size)
            System.arraycopy(token, 0, block, padEnd + 1 + SHA1_DIGEST_INFO.size, token.size)
            return block
        }

        fun generate(): AdbKey {
            val gen = KeyPairGenerator.getInstance("RSA")
            gen.initialize(RSAKeyGenParameterSpec(KEY_BITS, RSAKeyGenParameterSpec.F4))
            return AdbKey(gen.generateKeyPair())
        }

        /** Loads the key from [dir], creating and saving one on first use. */
        fun loadOrCreate(dir: File): AdbKey {
            val priv = File(dir, "adbkey")
            val pub = File(dir, "adbkey.pub")
            if (priv.exists() && pub.exists()) {
                runCatching {
                    val kf = KeyFactory.getInstance("RSA")
                    val privateKey = kf.generatePrivate(PKCS8EncodedKeySpec(priv.readBytes()))
                    val publicKey = kf.generatePublic(X509EncodedKeySpec(pub.readBytes()))
                    return AdbKey(KeyPair(publicKey, privateKey))
                }
            }
            val key = generate()
            dir.mkdirs()
            priv.writeBytes(key.keyPair.private.encoded)
            pub.writeBytes(key.keyPair.public.encoded)
            return key
        }

        /**
         * Android's mincrypt layout, all little-endian:
         * `int len (words); uint32 n0inv; uint32 n[len]; uint32 rr[len]; int exponent`.
         */
        fun encodePublicKey(key: RSAPublicKey): ByteArray {
            val n = key.modulus
            val words = (n.bitLength() + 31) / 32
            val r32 = BigInteger.ONE.shiftLeft(32)
            val n0inv = r32.subtract(n.mod(r32).modInverse(r32)) // -1 / n[0] mod 2^32
            val rr = BigInteger.ONE.shiftLeft(words * 32 * 2).mod(n) // R^2 mod n, R = 2^(32*len)

            val buf = ByteBuffer.allocate(4 + 4 + words * 4 * 2 + 4).order(ByteOrder.LITTLE_ENDIAN)
            buf.putInt(words)
            buf.putInt(n0inv.toInt())
            buf.put(toLittleEndian(n, words * 4))
            buf.put(toLittleEndian(rr, words * 4))
            buf.putInt(key.publicExponent.toInt())
            return buf.array()
        }

        private fun toLittleEndian(value: BigInteger, size: Int): ByteArray {
            val be = value.toByteArray() // big-endian, may have a leading sign byte
            val out = ByteArray(size)
            var i = 0
            var j = be.size - 1
            while (i < size && j >= 0) {
                out[i++] = be[j--]
            }
            return out
        }
    }
}
