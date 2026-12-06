package dev.flint.remote.net.adb

import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.TvException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.IOException
import java.io.OutputStream
import java.net.ConnectException
import java.net.InetSocketAddress
import java.net.NoRouteToHostException
import java.net.Socket
import java.net.SocketTimeoutException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger

/**
 * A minimal ADB-over-TCP client: handshake with RSA auth, then multiplexed streams
 * (`shell:...`, `tcp:...`). Blocking socket I/O with one reader thread; stream APIs suspend.
 */
class AdbConnection(
    private val host: String,
    private val port: Int,
    private val key: AdbKey,
) : Closeable {

    private var socket: Socket? = null
    private lateinit var input: DataInputStream
    private lateinit var output: OutputStream
    private val writeLock = Any()
    private val streams = ConcurrentHashMap<Int, AdbStream>()
    private val nextLocalId = AtomicInteger(1)

    @Volatile
    var isConnected: Boolean = false
        private set

    /** Largest payload the device accepts, from its CNXN reply. */
    @Volatile
    var maxPayload: Int = 4096
        private set

    /** e.g. `device::ro.product.name=...;ro.product.model=AFTMM;...` */
    @Volatile
    var banner: String = ""
        private set

    var onDisconnected: ((Throwable?) -> Unit)? = null

    /**
     * Connects and authenticates. Blocking; call from a background thread.
     *
     * If the TV doesn't know this phone's key yet, [onApprovalNeeded] is invoked and we wait up
     * to [approvalTimeoutMs] for the user to accept the "Allow USB debugging?" prompt on the TV.
     * Pass [allowNewKey] = false to fail fast instead (used for silent reconnects).
     */
    fun connect(
        onApprovalNeeded: () -> Unit = {},
        approvalTimeoutMs: Int = 90_000,
        allowNewKey: Boolean = true,
    ) {
        val s = Socket()
        try {
            s.tcpNoDelay = true
            s.keepAlive = true
            s.connect(InetSocketAddress(host, port), 4_000)
            s.soTimeout = 8_000
        } catch (e: IOException) {
            runCatching { s.close() }
            val why = when (e) {
                is ConnectException -> "ADB isn't accepting connections on $host. On the TV, turn on " +
                    "Settings → My Fire TV → Developer options → ADB debugging."
                is NoRouteToHostException, is SocketTimeoutException ->
                    "Can't reach $host. Is the TV on and on the same Wi-Fi?"
                else -> "Couldn't connect to $host: ${e.message}"
            }
            throw TvException(FailureKind.UNREACHABLE, why, e)
        }
        socket = s
        input = DataInputStream(BufferedInputStream(s.getInputStream(), 64 * 1024))
        output = BufferedOutputStream(s.getOutputStream(), 64 * 1024)

        var sentSignature = false
        var sentPublicKey = false
        try {
            send(AdbMessage.connect())
            while (true) {
                val msg = AdbMessage.read(input)
                when (msg.command) {
                    AdbMessage.CNXN -> {
                        maxPayload = msg.arg1.coerceIn(1024, AdbMessage.MAX_PAYLOAD)
                        banner = msg.payloadString
                        break
                    }
                    AdbMessage.AUTH -> {
                        if (msg.arg0 != AdbMessage.AUTH_TOKEN) continue
                        when {
                            !sentSignature -> {
                                send(AdbMessage.auth(AdbMessage.AUTH_SIGNATURE, key.sign(msg.payload)))
                                sentSignature = true
                            }
                            !sentPublicKey && allowNewKey -> {
                                send(AdbMessage.auth(AdbMessage.AUTH_RSAPUBLICKEY, key.adbPublicKey()))
                                sentPublicKey = true
                                s.soTimeout = approvalTimeoutMs
                                onApprovalNeeded()
                            }
                            else -> throw TvException(
                                FailureKind.NOT_PAIRED,
                                "The TV hasn't authorised this phone for ADB yet.",
                            )
                        }
                    }
                    AdbMessage.STLS -> throw TvException(
                        FailureKind.UNSUPPORTED,
                        "This TV only allows encrypted wireless debugging, which isn't supported yet. " +
                            "Use the standard (PIN) connection instead.",
                    )
                    else -> Unit // ignore anything else during the handshake
                }
            }
        } catch (e: TvException) {
            close()
            throw e
        } catch (e: SocketTimeoutException) {
            close()
            throw TvException(
                if (sentPublicKey) FailureKind.NOT_PAIRED else FailureKind.UNREACHABLE,
                if (sentPublicKey) "Timed out waiting for you to tap Allow on the TV."
                else "ADB on the TV stopped responding.",
                e,
            )
        } catch (e: IOException) {
            close()
            throw TvException(
                FailureKind.NOT_PAIRED,
                if (sentPublicKey) "The TV declined the connection. Try again and choose Allow."
                else "The TV closed the ADB connection. Make sure ADB debugging is on.",
                e,
            )
        }

        s.soTimeout = 0
        isConnected = true
        Thread(::readLoop, "adb-reader-$host").apply { isDaemon = true }.start()
    }

    /** Opens a stream such as `shell:` or `shell:pm list packages`. */
    suspend fun open(destination: String, timeoutMs: Long = 5_000): AdbStream {
        if (!isConnected) throw TvException(FailureKind.UNREACHABLE, "Not connected to ADB.")
        val id = nextLocalId.getAndIncrement()
        val stream = AdbStream(id, this)
        streams[id] = stream
        try {
            send(AdbMessage.open(id, destination))
            withTimeout(timeoutMs) { stream.opened.await() }
        } catch (e: Exception) {
            streams.remove(id)
            throw if (e is TvException) e else TvException(FailureKind.FAILED, "ADB couldn't open $destination", e)
        }
        return stream
    }

    /** Runs a one-off shell command and returns its output. */
    suspend fun exec(command: String, timeoutMs: Long = 8_000): String {
        val stream = open("shell:$command")
        return stream.readUntilClosed(timeoutMs)
    }

    internal fun send(message: AdbMessage) {
        val bytes = message.encode()
        try {
            synchronized(writeLock) {
                output.write(bytes)
                output.flush()
            }
        } catch (e: IOException) {
            handleDisconnect(e)
            throw TvException(FailureKind.UNREACHABLE, "Lost the ADB connection to the TV.", e)
        }
    }

    internal fun forget(stream: AdbStream) {
        streams.remove(stream.localId)
    }

    private fun readLoop() {
        try {
            while (isConnected) {
                val msg = AdbMessage.read(input)
                when (msg.command) {
                    AdbMessage.OKAY -> {
                        val stream = streams[msg.arg1] ?: continue
                        if (stream.remoteId == 0) {
                            stream.remoteId = msg.arg0
                            stream.opened.complete(Unit)
                        }
                        stream.writeReady.trySend(Unit)
                    }
                    AdbMessage.WRTE -> {
                        val stream = streams[msg.arg1]
                        // Acknowledge so the device keeps sending.
                        send(AdbMessage.okay(msg.arg1, msg.arg0))
                        stream?.incoming?.trySend(msg.payload)
                    }
                    AdbMessage.CLSE -> {
                        val stream = streams.remove(msg.arg1) ?: continue
                        if (stream.remoteId == 0) {
                            stream.opened.completeExceptionally(
                                TvException(FailureKind.FAILED, "The TV refused the ADB stream."),
                            )
                        }
                        stream.markClosed()
                    }
                    else -> Unit
                }
            }
        } catch (e: Exception) {
            handleDisconnect(e)
        }
    }

    private fun handleDisconnect(cause: Throwable?) {
        if (!isConnected && socket == null) return
        val wasConnected = isConnected
        isConnected = false
        runCatching { socket?.close() }
        socket = null
        for (stream in streams.values) {
            stream.opened.completeExceptionally(
                TvException(FailureKind.UNREACHABLE, "Lost the ADB connection.", cause),
            )
            stream.markClosed()
        }
        streams.clear()
        if (wasConnected) onDisconnected?.invoke(cause)
    }

    override fun close() {
        val wasConnected = isConnected
        isConnected = false
        runCatching { socket?.close() }
        socket = null
        for (stream in streams.values) stream.markClosed()
        streams.clear()
        if (wasConnected) onDisconnected?.invoke(null)
    }
}

/** One multiplexed ADB stream. */
class AdbStream internal constructor(
    val localId: Int,
    private val connection: AdbConnection,
) {
    @Volatile
    internal var remoteId: Int = 0
    internal val opened = CompletableDeferred<Unit>()
    internal val incoming = Channel<ByteArray>(Channel.UNLIMITED)
    internal val writeReady = Channel<Unit>(Channel.CONFLATED)

    @Volatile
    var isClosed: Boolean = false
        private set

    /** Writes data, honouring ADB flow control (one outstanding WRTE until the device's OKAY). */
    suspend fun write(data: ByteArray) {
        var offset = 0
        val max = connection.maxPayload
        while (offset < data.size) {
            if (isClosed) throw TvException(FailureKind.UNREACHABLE, "The ADB stream closed.")
            val ready = withTimeoutOrNull(5_000) { writeReady.receiveCatching() }
            if (ready == null || ready.isClosed) {
                throw TvException(FailureKind.UNREACHABLE, "The TV stopped responding over ADB.")
            }
            val end = minOf(data.size, offset + max)
            connection.send(AdbMessage.write(localId, remoteId, data.copyOfRange(offset, end)))
            offset = end
        }
    }

    suspend fun write(text: String) = write(text.toByteArray(Charsets.UTF_8))

    /** Collects everything the device sends until it closes the stream (or [timeoutMs] passes). */
    suspend fun readUntilClosed(timeoutMs: Long): String {
        val out = StringBuilder()
        withTimeoutOrNull(timeoutMs) {
            for (chunk in incoming) out.append(String(chunk, Charsets.UTF_8))
        }
        if (!isClosed) close()
        return out.toString()
    }

    /** Discards output (used for the long-lived interactive shell). */
    suspend fun drain() {
        while (incoming.receiveCatching().isSuccess) Unit
    }

    fun close() {
        if (isClosed) return
        if (remoteId != 0) runCatching { connection.send(AdbMessage.close(localId, remoteId)) }
        connection.forget(this)
        markClosed()
    }

    internal fun markClosed() {
        isClosed = true
        incoming.close()
        writeReady.close()
    }
}
