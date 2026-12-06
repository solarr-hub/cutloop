package dev.flint.remote.net.adb

import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.KnownApps
import dev.flint.remote.net.TvApp
import dev.flint.remote.net.TvException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * Fire TV control over ADB (Developer options → ADB debugging). Unlocks things the built-in
 * remote service can't do: reliable volume/mute over HDMI-CEC, power, the full installed-apps
 * list and any Android key.
 *
 * Key presses go through one long-lived interactive shell so each press doesn't pay for a new
 * stream; `input keyevent` runs on the TV in order.
 */
class AdbBackend(
    val host: String,
    private val key: AdbKey,
    private val port: Int = DEFAULT_PORT,
) {
    private val mutex = Mutex()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var connection: AdbConnection? = null
    private var shell: AdbStream? = null

    val isConnected: Boolean get() = connection?.isConnected == true

    /** Model string from the device banner, e.g. "AFTKA". */
    val model: String?
        get() = connection?.banner
            ?.split(';')
            ?.firstOrNull { it.contains("ro.product.model=") }
            ?.substringAfter("ro.product.model=")
            ?.takeIf { it.isNotBlank() }

    /** First-time connect; may show "Allow USB debugging?" on the TV. */
    suspend fun connect(onApprovalNeeded: () -> Unit = {}) = mutex.withLock {
        openConnection(allowNewKey = true, onApprovalNeeded = onApprovalNeeded)
    }

    suspend fun pressKey(keyCode: Int) = shellCommand("input keyevent $keyCode")

    suspend fun sendText(text: String) {
        if (text.isEmpty()) return
        // `input text` treats %s as a space and can't type every character; quote for the shell.
        val arg = text.replace(" ", "%s")
        shellCommand("input text " + shellQuote(arg))
    }

    suspend fun launchApp(packageName: String) {
        require(PACKAGE_RE.matches(packageName)) { "Bad package name" }
        // Fire TV apps register a LEANBACK_LAUNCHER activity; fall back to the phone launcher one.
        val cmd = "c=\$(cmd package resolve-activity --brief -c android.intent.category.LEANBACK_LAUNCHER " +
            "$packageName 2>/dev/null | tail -n 1); case \"\$c\" in */*) am start -n \"\$c\" ;; " +
            "*) monkey -p $packageName -c android.intent.category.LAUNCHER 1 ;; esac"
        val out = exec(cmd)
        if (out.contains("No activities found", ignoreCase = true) ||
            out.contains("Error:", ignoreCase = true) && !out.contains("Starting:")
        ) {
            throw TvException(FailureKind.FAILED, "Couldn't open that app. Is it installed?")
        }
    }

    suspend fun openSettings() {
        exec("am start -a android.settings.SETTINGS")
    }

    /** Installed apps: everything user-installed plus well-known built-ins that are present. */
    suspend fun apps(): List<TvApp> {
        val all = parsePackages(exec("pm list packages"))
        val thirdParty = parsePackages(exec("pm list packages -3")).toSet()
        return all
            .filter { it in thirdParty || it in KnownApps.names }
            .map { TvApp(it, KnownApps.labelFor(it)) }
            .distinctBy { it.packageName }
            .sortedBy { it.name.lowercase() }
    }

    /** The name set under Settings → My Fire TV → About, if any. */
    suspend fun deviceName(): String? =
        exec("settings get global device_name").trim().takeIf { it.isNotEmpty() && it != "null" }

    fun close() {
        runCatching { shell?.close() }
        runCatching { connection?.close() }
        shell = null
        connection = null
    }

    fun dispose() {
        close()
        scope.cancel()
    }

    // ---------------------------------------------------------------------------------------

    private suspend fun openConnection(allowNewKey: Boolean, onApprovalNeeded: () -> Unit = {}) {
        close()
        val conn = AdbConnection(host, port, key)
        // The handshake blocks (up to 90 s while the TV shows its prompt). If the caller gives
        // up, close the socket so the blocked read ends now instead of at the timeout.
        coroutineScope {
            val handshake = async(Dispatchers.IO) {
                conn.connect(onApprovalNeeded = onApprovalNeeded, allowNewKey = allowNewKey)
            }
            try {
                handshake.await()
            } catch (e: CancellationException) {
                conn.close()
                throw e
            }
        }
        connection = conn
    }

    /** Reconnects silently if the link dropped (the key is already authorised by then). */
    private suspend fun ensureConnection(): AdbConnection {
        connection?.takeIf { it.isConnected }?.let { return it }
        openConnection(allowNewKey = false)
        return connection!!
    }

    private suspend fun ensureShell(): AdbStream {
        shell?.takeIf { !it.isClosed && connection?.isConnected == true }?.let { return it }
        val conn = ensureConnection()
        val stream = conn.open("shell:")
        scope.launch { stream.drain() }
        shell = stream
        return stream
    }

    private suspend fun shellCommand(command: String) = mutex.withLock {
        try {
            ensureShell().write("$command\n")
        } catch (e: TvException) {
            if (e.kind == FailureKind.NOT_PAIRED) throw e
            // One retry on a fresh connection: Wi-Fi blips and TV sleep drop idle sockets.
            shell = null
            runCatching { connection?.close() }
            connection = null
            ensureShell().write("$command\n")
        }
    }

    private suspend fun exec(command: String, timeoutMs: Long = 8_000): String = mutex.withLock {
        try {
            ensureConnection().exec(command, timeoutMs)
        } catch (e: TvException) {
            if (e.kind == FailureKind.NOT_PAIRED) throw e
            shell = null
            runCatching { connection?.close() }
            connection = null
            ensureConnection().exec(command, timeoutMs)
        }
    }

    companion object {
        const val DEFAULT_PORT = 5555
        private val PACKAGE_RE = Regex("^[A-Za-z0-9_]+(\\.[A-Za-z0-9_]+)+$")

        fun shellQuote(s: String): String = "'" + s.replace("'", "'\\''") + "'"

        fun parsePackages(output: String): List<String> =
            output.lineSequence()
                .map { it.trim() }
                .filter { it.startsWith("package:") }
                .map { it.removePrefix("package:").substringAfterLast('=').trim() }
                .filter { PACKAGE_RE.matches(it) }
                .toList()
    }
}
