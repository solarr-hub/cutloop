package dev.flint.remote.net.adb

import java.io.DataInputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * One ADB transport packet: a 24-byte little-endian header followed by an optional payload.
 * See AOSP `packages/modules/adb/protocol.txt`.
 */
class AdbMessage(
    val command: Int,
    val arg0: Int,
    val arg1: Int,
    val payload: ByteArray = EMPTY,
) {
    fun encode(): ByteArray {
        val buf = ByteBuffer.allocate(HEADER_SIZE + payload.size).order(ByteOrder.LITTLE_ENDIAN)
        buf.putInt(command)
        buf.putInt(arg0)
        buf.putInt(arg1)
        buf.putInt(payload.size)
        buf.putInt(checksum(payload))
        buf.putInt(command.inv())
        buf.put(payload)
        return buf.array()
    }

    val payloadString: String get() = String(payload, Charsets.UTF_8)

    override fun toString(): String = "${commandName(command)}($arg0, $arg1, ${payload.size}b)"

    companion object {
        const val HEADER_SIZE = 24

        const val SYNC = 0x434e5953
        const val CNXN = 0x4e584e43
        const val OPEN = 0x4e45504f
        const val OKAY = 0x59414b4f
        const val CLSE = 0x45534c43
        const val WRTE = 0x45545257
        const val AUTH = 0x48545541
        const val STLS = 0x534c5453

        /** Original protocol version: payload checksums are required, so we always send them. */
        const val VERSION = 0x01000000
        const val MAX_PAYLOAD = 256 * 1024

        const val AUTH_TOKEN = 1
        const val AUTH_SIGNATURE = 2
        const val AUTH_RSAPUBLICKEY = 3

        private val EMPTY = ByteArray(0)

        /** Legacy "CRC": the unsigned sum of payload bytes. */
        fun checksum(data: ByteArray): Int {
            var sum = 0
            for (b in data) sum += b.toInt() and 0xff
            return sum
        }

        fun read(input: DataInputStream): AdbMessage {
            val header = ByteArray(HEADER_SIZE)
            input.readFully(header)
            val h = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
            val command = h.int
            val arg0 = h.int
            val arg1 = h.int
            val length = h.int
            h.int // checksum: not verified, newer devices send 0
            val magic = h.int
            if (magic != command.inv()) throw IOException("Bad ADB packet (magic mismatch)")
            if (length < 0 || length > 16 * 1024 * 1024) throw IOException("Bad ADB packet length $length")
            val payload = if (length == 0) EMPTY else ByteArray(length).also { input.readFully(it) }
            return AdbMessage(command, arg0, arg1, payload)
        }

        fun connect(): AdbMessage =
            AdbMessage(CNXN, VERSION, MAX_PAYLOAD, "host::flint\u0000".toByteArray())

        fun auth(type: Int, data: ByteArray) = AdbMessage(AUTH, type, 0, data)

        fun open(localId: Int, destination: String) =
            AdbMessage(OPEN, localId, 0, (destination + "\u0000").toByteArray())

        fun okay(localId: Int, remoteId: Int) = AdbMessage(OKAY, localId, remoteId)

        fun write(localId: Int, remoteId: Int, data: ByteArray) = AdbMessage(WRTE, localId, remoteId, data)

        fun close(localId: Int, remoteId: Int) = AdbMessage(CLSE, localId, remoteId)

        fun commandName(c: Int): String = when (c) {
            SYNC -> "SYNC"; CNXN -> "CNXN"; OPEN -> "OPEN"; OKAY -> "OKAY"
            CLSE -> "CLSE"; WRTE -> "WRTE"; AUTH -> "AUTH"; STLS -> "STLS"
            else -> "0x" + Integer.toHexString(c)
        }
    }
}
