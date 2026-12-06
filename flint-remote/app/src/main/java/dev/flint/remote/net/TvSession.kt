package dev.flint.remote.net

import dev.flint.remote.data.SavedDevice
import dev.flint.remote.net.adb.AdbBackend
import dev.flint.remote.net.adb.AdbKey
import dev.flint.remote.net.lightning.LightningClient
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import java.util.concurrent.ConcurrentHashMap

/**
 * A live connection to one Fire TV. It can hold up to two links at once and routes each
 * command to the one that does it best:
 *
 *  - the built-in remote service (PIN pairing): fast navigation, text, app launch;
 *  - ADB (developer mode): volume/mute, power, installed apps, any key.
 *
 * If one link can't do something (or is down), the other is tried before giving up.
 */
class TvSession(
    val device: SavedDevice,
    adbKey: () -> AdbKey,
    builtInFactory: (SavedDevice) -> LightningClient? = { d -> d.token?.let { LightningClient(d.host, it) } },
    adbFactory: (SavedDevice) -> AdbBackend? = { d -> if (d.adb) AdbBackend(d.host, adbKey()) else null },
) {
    val builtIn: LightningClient? = builtInFactory(device)
    val adb: AdbBackend? = adbFactory(device)

    /** Keys the built-in service turned out not to support on this TV. */
    private val builtInUnsupported: MutableSet<RemoteKey> = ConcurrentHashMap.newKeySet()

    @Volatile
    var builtInUp = false
        private set

    val adbUp: Boolean get() = adb?.isConnected == true

    data class LinkStatus(val builtIn: Boolean, val adb: Boolean)

    /**
     * Brings up every configured link. Succeeds if at least one works; otherwise throws the
     * most useful error (e.g. "not paired" beats "unreachable").
     */
    suspend fun connect(onAdbApprovalNeeded: () -> Unit = {}): LinkStatus = coroutineScope {
        val b = builtIn?.let { client ->
            async {
                runCatching {
                    client.wake()
                    try {
                        client.status()
                    } catch (e: TvException) {
                        // The status route isn't on every firmware; only auth/reachability matter.
                        if (e.kind == FailureKind.NOT_PAIRED || e.kind == FailureKind.UNREACHABLE) throw e
                    }
                    Unit
                }
            }
        }
        val a = adb?.let { backend -> async { runCatching { backend.connect(onAdbApprovalNeeded) } } }
        val builtInResult = b?.await()
        val adbResult = a?.await()
        builtInUp = builtInResult?.isSuccess == true
        val status = LinkStatus(builtInUp, adbResult?.isSuccess == true)
        if (!status.builtIn && !status.adb) {
            val errors = listOfNotNull(builtInResult?.exceptionOrNull(), adbResult?.exceptionOrNull())
            val best = errors.filterIsInstance<TvException>().minByOrNull { severity(it.kind) }
                ?: errors.firstOrNull()
            throw best as? TvException
                ?: TvException(FailureKind.UNREACHABLE, best?.message ?: "Couldn't connect.", best)
        }
        status
    }

    suspend fun press(key: RemoteKey) {
        val routes = buildList<suspend () -> Unit> {
            val viaBuiltIn = builtIn?.takeIf { key !in builtInUnsupported && builtInCanPress(key) }
            val viaAdb = adb
            val builtInRoute: (suspend () -> Unit)? = viaBuiltIn?.let { c -> suspend { pressBuiltIn(c, key) } }
            val adbRoute: (suspend () -> Unit)? = viaAdb?.let { a -> suspend { a.pressKey(key.keyCode) } }
            // ADB is more dependable for volume and power; the built-in service is snappier for the rest.
            val ordered = if (key.isVolume || key == RemoteKey.POWER || key == RemoteKey.WAKE) {
                listOf(adbRoute, builtInRoute)
            } else {
                listOf(builtInRoute, adbRoute)
            }
            ordered.forEach { route -> if (route != null) add(route) }
        }
        if (routes.isEmpty()) throw unsupported(key)
        try {
            runRoutes(routes) { e ->
                if (e.kind == FailureKind.UNSUPPORTED && builtIn != null) builtInUnsupported.add(key)
            }
        } catch (e: TvException) {
            if (e.kind == FailureKind.UNSUPPORTED && adb == null) throw unsupported(key)
            throw e
        }
    }

    suspend fun sendText(text: String) {
        val routes = buildList<suspend () -> Unit> {
            builtIn?.let { c -> add { c.sendText(text) } }
            adb?.let { a -> add { a.sendText(text) } }
        }
        runRoutes(routes)
    }

    suspend fun launchApp(packageName: String) {
        val routes = buildList<suspend () -> Unit> {
            builtIn?.let { c -> add { c.launchApp(packageName) } }
            adb?.let { a -> add { a.launchApp(packageName) } }
        }
        runRoutes(routes)
    }

    /** Installed apps from whichever link can list them; empty if none can. */
    suspend fun apps(): List<TvApp> {
        builtIn?.let { c ->
            runCatching { c.apps() }.getOrNull()?.takeIf { it.isNotEmpty() }?.let { return it }
        }
        adb?.let { a ->
            runCatching { a.apps() }.getOrNull()?.takeIf { it.isNotEmpty() }?.let { return it }
        }
        return emptyList()
    }

    suspend fun openTvSettings() {
        val a = adb ?: throw TvException(
            FailureKind.UNSUPPORTED,
            "Opening TV settings needs Developer mode (ADB).",
        )
        a.openSettings()
    }

    fun close() {
        adb?.dispose()
    }

    // ---------------------------------------------------------------------------------------

    private fun builtInCanPress(key: RemoteKey): Boolean =
        key.lightningAction != null || key == RemoteKey.PLAY_PAUSE ||
            key == RemoteKey.REWIND || key == RemoteKey.FAST_FORWARD || key == RemoteKey.WAKE

    private suspend fun pressBuiltIn(client: LightningClient, key: RemoteKey) {
        when (key) {
            RemoteKey.PLAY_PAUSE -> client.playPause()
            RemoteKey.REWIND -> client.scan(forward = false)
            RemoteKey.FAST_FORWARD -> client.scan(forward = true)
            RemoteKey.WAKE -> {
                client.wake()
                client.key("home")
            }
            else -> client.key(key.lightningAction!!)
        }
        builtInUp = true
    }

    private suspend fun runRoutes(
        routes: List<suspend () -> Unit>,
        onRouteFailed: (TvException) -> Unit = {},
    ) {
        var lastError: TvException? = null
        for ((i, route) in routes.withIndex()) {
            try {
                route()
                return
            } catch (e: TvException) {
                onRouteFailed(e)
                lastError = e
                val hasNext = i < routes.lastIndex
                // A broken pairing on one link shouldn't hide a working second link.
                if (!hasNext) break
            }
        }
        throw lastError ?: TvException(FailureKind.FAILED, "Command failed.")
    }

    private fun unsupported(key: RemoteKey) = TvException(
        FailureKind.UNSUPPORTED,
        when {
            key.isVolume -> "Volume control needs Developer mode (ADB) on this TV."
            else -> "That button needs Developer mode (ADB) on this TV."
        },
    )

    private fun severity(kind: FailureKind) = when (kind) {
        FailureKind.NOT_PAIRED -> 0
        FailureKind.UNSUPPORTED -> 1
        FailureKind.FAILED -> 2
        FailureKind.UNREACHABLE -> 3
    }
}
