package dev.flint.remote

import dev.flint.remote.net.adb.AdbKey
import dev.flint.remote.net.adb.AdbMessage
import java.io.BufferedInputStream
import java.io.DataInputStream
import java.math.BigInteger
import java.net.ServerSocket
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Base64
import java.util.Collections
import java.util.concurrent.CopyOnWriteArrayList
import javax.crypto.Cipher
import kotlin.concurrent.thread
import kotlin.random.Random

/**
 * A tiny stand-in for adbd on a Fire TV: RSA auth like the real thing (verifies signatures,
 * "prompts" for unknown keys), plus `shell:` streams that record what's typed.
 */
class FakeAdbd(private val approveNewKeys: Boolean = true) : AutoCloseable {
    private val server = ServerSocket(0)
    val port: Int get() = server.localPort

    private val authorized = CopyOnWriteArrayList<Pair<BigInteger, BigInteger>>()
    val shellInput: MutableList<String> = Collections.synchronizedList(mutableListOf())
    val execCommands: MutableList<String> = Collections.synchronizedList(mutableListOf())

    @Volatile
    var prompts = 0
        private set

    /** Output for one-off `shell:<cmd>` streams. */
    var execResponder: (String) -> String = { cmd -> if (cmd.startsWith("echo ")) cmd.removePrefix("echo ") + "\n" else "" }

    init {
        thread(isDaemon = true, name = "fake-adbd") {
            while (!server.isClosed) {
                val socket = runCatching { server.accept() }.getOrNull() ?: break
                thread(isDaemon = true) { runCatching { serve(socket) } }
            }
        }
    }

    private fun serve(socket: Socket) = socket.use { s ->
        val input = DataInputStream(BufferedInputStream(s.getInputStream()))
        val out = s.getOutputStream()
        fun send(m: AdbMessage) = synchronized(out) { out.write(m.encode()); out.flush() }

        val cnxn = AdbMessage.read(input)
        check(cnxn.command == AdbMessage.CNXN)
        var token = Random.nextBytes(20)
        send(AdbMessage(AdbMessage.AUTH, AdbMessage.AUTH_TOKEN, 0, token))
        while (true) {
            val m = AdbMessage.read(input)
            check(m.command == AdbMessage.AUTH)
            if (m.arg0 == AdbMessage.AUTH_SIGNATURE) {
                if (authorized.any { (n, e) -> verifies(n, e, token, m.payload) }) break
                token = Random.nextBytes(20)
                send(AdbMessage(AdbMessage.AUTH, AdbMessage.AUTH_TOKEN, 0, token))
            } else if (m.arg0 == AdbMessage.AUTH_RSAPUBLICKEY) {
                prompts++
                if (!approveNewKeys) return@use
                authorized += decodeMincrypt(m.payloadString.substringBefore(' '))
                break
            }
        }
        send(AdbMessage(AdbMessage.CNXN, AdbMessage.VERSION, 4096, "device::ro.product.name=test;ro.product.model=AFTTEST;".toByteArray()))

        val remoteFor = HashMap<Int, Int>()
        var nextRemote = 100
        while (true) {
            val m = runCatching { AdbMessage.read(input) }.getOrNull() ?: return@use
            when (m.command) {
                AdbMessage.OPEN -> {
                    val dest = m.payloadString.trimEnd('\u0000')
                    val local = m.arg0
                    val remote = nextRemote++
                    remoteFor[local] = remote
                    send(AdbMessage.okay(remote, local))
                    if (dest != "shell:") {
                        val cmd = dest.removePrefix("shell:")
                        execCommands += cmd
                        val output = execResponder(cmd)
                        if (output.isNotEmpty()) send(AdbMessage.write(remote, local, output.toByteArray()))
                        send(AdbMessage.close(remote, local))
                    }
                }
                AdbMessage.WRTE -> {
                    shellInput += String(m.payload)
                    send(AdbMessage.okay(m.arg1, m.arg0))
                }
                else -> Unit
            }
        }
    }

    private fun verifies(n: BigInteger, e: BigInteger, token: ByteArray, sig: ByteArray): Boolean {
        val key = java.security.KeyFactory.getInstance("RSA")
            .generatePublic(java.security.spec.RSAPublicKeySpec(n, e))
        val c = Cipher.getInstance("RSA/ECB/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key)
        return runCatching { c.doFinal(sig) }.getOrNull()?.contentEquals(AdbKey.paddedDigest(token, 256)) == true
    }

    private fun decodeMincrypt(b64: String): Pair<BigInteger, BigInteger> {
        val buf = ByteBuffer.wrap(Base64.getDecoder().decode(b64)).order(ByteOrder.LITTLE_ENDIAN)
        val words = buf.int
        buf.int // n0inv
        val nLe = ByteArray(words * 4).also { buf.get(it) }
        ByteArray(words * 4).also { buf.get(it) } // rr
        val exponent = buf.int
        return BigInteger(1, nLe.reversedArray()) to BigInteger.valueOf(exponent.toLong())
    }

    override fun close() = server.close()
}
