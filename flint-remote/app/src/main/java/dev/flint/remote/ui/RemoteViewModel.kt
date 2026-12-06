package dev.flint.remote.ui

import android.app.Application
import android.os.Build
import android.os.SystemClock
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.flint.remote.FlintApp
import dev.flint.remote.data.DiscoveredTv
import dev.flint.remote.data.SavedDevice
import dev.flint.remote.data.Settings
import dev.flint.remote.net.Discovery
import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.KnownApps
import dev.flint.remote.net.RemoteKey
import dev.flint.remote.net.TvApp
import dev.flint.remote.net.TvException
import dev.flint.remote.net.TvSession
import dev.flint.remote.net.adb.AdbBackend
import dev.flint.remote.net.lightning.LightningClient
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.UUID
import java.util.concurrent.atomic.AtomicInteger

sealed interface Screen {
    data object Devices : Screen
    data object Pairing : Screen
    data object Remote : Screen
    data object Settings : Screen
}

sealed interface ConnState {
    data object Idle : ConnState
    data object Connecting : ConnState
    data object ApproveOnTv : ConnState
    data class Connected(val builtIn: Boolean, val adb: Boolean) : ConnState
    data class Failed(val kind: FailureKind, val message: String) : ConnState
}

enum class PairMethod { PIN, ADB }

enum class PairStep { REQUESTING_PIN, ENTER_PIN, VERIFYING, ADB_INSTRUCTIONS, ADB_CONNECTING, ADB_APPROVE, FAILED }

data class PairingState(
    val host: String,
    val name: String,
    val model: String? = null,
    val uuid: String? = null,
    val method: PairMethod = PairMethod.PIN,
    val step: PairStep = PairStep.REQUESTING_PIN,
    val error: String? = null,
    /** Set when adding a connection type to a TV that's already saved. */
    val existingId: String? = null,
)

data class AppsState(
    val loading: Boolean = false,
    val apps: List<TvApp> = emptyList(),
    /** False when showing the built-in fallback list because the TV couldn't list its apps. */
    val fromTv: Boolean = false,
    val loadedFor: String? = null,
)

class RemoteViewModel(application: Application) : AndroidViewModel(application) {

    private val app = application as FlintApp
    private val store = app.store
    private val discovery = Discovery(application)

    val devices: StateFlow<List<SavedDevice>> = store.devices
    val settings: StateFlow<Settings> = store.settings

    private val _screen = MutableStateFlow<Screen>(Screen.Devices)
    val screen: StateFlow<Screen> = _screen.asStateFlow()

    private val _activeId = MutableStateFlow(store.activeDeviceId)
    val activeId: StateFlow<String?> = _activeId.asStateFlow()

    private val _conn = MutableStateFlow<ConnState>(ConnState.Idle)
    val conn: StateFlow<ConnState> = _conn.asStateFlow()

    private val _discovered = MutableStateFlow<List<DiscoveredTv>>(emptyList())
    val discovered: StateFlow<List<DiscoveredTv>> = _discovered.asStateFlow()

    private val _scanning = MutableStateFlow(false)
    val scanning: StateFlow<Boolean> = _scanning.asStateFlow()

    private val _pairing = MutableStateFlow<PairingState?>(null)
    val pairing: StateFlow<PairingState?> = _pairing.asStateFlow()

    private val _apps = MutableStateFlow(AppsState())
    val apps: StateFlow<AppsState> = _apps.asStateFlow()

    private val _messages = MutableSharedFlow<String>(extraBufferCapacity = 8)
    val messages: SharedFlow<String> = _messages.asSharedFlow()

    private var session: TvSession? = null
    private var connectJob: Job? = null
    private var scanJob: Job? = null
    private var pairJob: Job? = null
    private var keepAliveJob: Job? = null
    private var pairClient: LightningClient? = null
    private var inForeground = false

    /** Commands run strictly in order; held-down repeats are dropped if the TV falls behind. */
    private data class Command(val queuedAt: Long, val block: suspend (TvSession) -> Unit)

    private val commands = Channel<Command>(capacity = 64)
    private val pending = AtomicInteger(0)

    init {
        val active = store.device(store.activeDeviceId) ?: devices.value.firstOrNull()
        if (active != null) {
            _activeId.value = active.id
            _screen.value = Screen.Remote
            connect(active)
        } else {
            startScan()
        }
        viewModelScope.launch(Dispatchers.IO) { runCommands() }
    }

    // ------------------------------------------------------------------ navigation

    fun navigate(screen: Screen) {
        if (screen == Screen.Devices) startScan()
        _screen.value = screen
    }

    /** Returns false when there's nowhere to go back to (let the system finish the app). */
    fun back(): Boolean {
        when (_screen.value) {
            Screen.Pairing -> {
                cancelPairing()
                return true
            }
            Screen.Settings -> {
                _screen.value = if (session != null) Screen.Remote else Screen.Devices
                return true
            }
            Screen.Devices -> {
                if (session != null) {
                    _screen.value = Screen.Remote
                    return true
                }
                return false
            }
            Screen.Remote -> return false
        }
    }

    fun onForeground() {
        inForeground = true
        val state = _conn.value
        val device = store.device(_activeId.value)
        if (device != null && (state is ConnState.Failed || state is ConnState.Idle)) connect(device)
        startKeepAlive()
    }

    fun onBackground() {
        inForeground = false
        keepAliveJob?.cancel()
    }

    // ------------------------------------------------------------------ discovery

    fun startScan() {
        if (scanJob?.isActive == true) return
        scanJob = viewModelScope.launch {
            _scanning.value = true
            try {
                discovery.scan().collect { tv -> onDiscovered(tv) }
            } finally {
                _scanning.value = false
            }
        }
    }

    private fun onDiscovered(tv: DiscoveredTv) {
        _discovered.update { list ->
            val existing = list.firstOrNull { it.host == tv.host }
            when {
                existing == null -> list + tv
                // Prefer the richer SSDP entry (real name/model) over a bare port-scan hit.
                existing.source == "scan" && tv.source == "ssdp" -> list.map { if (it.host == tv.host) tv else it }
                else -> list
            }
        }
        // A saved TV that moved to a new IP address: follow it.
        val saved = tv.uuid?.let { uuid -> devices.value.firstOrNull { it.uuid == uuid } }
        if (saved != null && saved.host != tv.host) {
            val moved = saved.copy(host = tv.host)
            store.upsert(moved)
            if (saved.id == _activeId.value && _conn.value is ConnState.Failed) connect(moved)
        }
    }

    // ------------------------------------------------------------------ pairing

    fun beginPairing(tv: DiscoveredTv, method: PairMethod = PairMethod.PIN) {
        val saved = store.findByHostOrUuid(tv.host, tv.uuid)
        _pairing.value = PairingState(
            host = tv.host,
            name = saved?.name ?: tv.name,
            model = tv.model ?: saved?.model,
            uuid = tv.uuid ?: saved?.uuid,
            method = method,
            step = if (method == PairMethod.PIN) PairStep.REQUESTING_PIN else PairStep.ADB_INSTRUCTIONS,
            existingId = saved?.id,
        )
        _screen.value = Screen.Pairing
        if (method == PairMethod.PIN) requestPin()
    }

    fun beginManual(hostInput: String, method: PairMethod) {
        val host = hostInput.trim().removePrefix("http://").removePrefix("https://").substringBefore('/')
            .substringBefore(':')
        if (!HOST_RE.matches(host)) {
            emit("That doesn't look like an IP address. It's under Settings → My Fire TV → About → Network.")
            return
        }
        beginPairing(DiscoveredTv(host = host, name = "Fire TV", source = "manual"), method)
    }

    /** Re-pair the active TV, e.g. after its token stopped working. */
    fun repairActive(method: PairMethod = PairMethod.PIN) {
        val d = store.device(_activeId.value) ?: return
        beginPairing(DiscoveredTv(d.host, d.name, d.model, d.uuid, "saved"), method)
    }

    fun switchPairMethod(method: PairMethod) {
        val p = _pairing.value ?: return
        beginPairing(DiscoveredTv(p.host, p.name, p.model, p.uuid, "switch"), method)
    }

    fun requestPin() {
        val p = _pairing.value ?: return
        pairJob?.cancel()
        _pairing.value = p.copy(method = PairMethod.PIN, step = PairStep.REQUESTING_PIN, error = null)
        pairJob = viewModelScope.launch {
            val client = LightningClient(p.host).also { pairClient = it }
            try {
                client.showPin("Flint Remote (${Build.MODEL})")
                _pairing.update { it?.copy(step = PairStep.ENTER_PIN) }
            } catch (e: TvException) {
                _pairing.update {
                    it?.copy(
                        step = PairStep.FAILED,
                        error = if (e.kind == FailureKind.UNREACHABLE) {
                            "Couldn't reach the TV's remote service at ${p.host}. Make sure the TV is on " +
                                "and on this Wi-Fi network. If it still fails, try Developer mode."
                        } else {
                            e.message
                        },
                    )
                }
            }
        }
    }

    fun submitPin(pin: String) {
        val p = _pairing.value ?: return
        val client = pairClient ?: LightningClient(p.host).also { pairClient = it }
        pairJob?.cancel()
        _pairing.value = p.copy(step = PairStep.VERIFYING, error = null)
        pairJob = viewModelScope.launch {
            try {
                val token = client.verifyPin(pin)
                if (token == null) {
                    _pairing.update { it?.copy(step = PairStep.ENTER_PIN, error = "That code didn't match. Try again.") }
                    return@launch
                }
                val existing = p.existingId?.let { store.device(it) }
                val device = (existing ?: newDevice(p)).copy(
                    token = token,
                    host = p.host,
                    uuid = p.uuid ?: existing?.uuid,
                    model = p.model ?: existing?.model,
                    lastUsed = System.currentTimeMillis(),
                )
                finishPairing(device)
            } catch (e: TvException) {
                _pairing.update { it?.copy(step = PairStep.ENTER_PIN, error = e.message) }
            }
        }
    }

    private fun connectAdbForPairing() {
        val p = _pairing.value ?: return
        pairJob?.cancel()
        _pairing.value = p.copy(method = PairMethod.ADB, step = PairStep.ADB_CONNECTING, error = null)
        pairJob = viewModelScope.launch {
            val backend = withContext(Dispatchers.Default) { AdbBackend(p.host, app.adbKey) }
            try {
                backend.connect(onApprovalNeeded = {
                    _pairing.update { it?.copy(step = PairStep.ADB_APPROVE) }
                })
                val name = runCatching { backend.deviceName() }.getOrNull()
                val existing = p.existingId?.let { store.device(it) }
                val device = (existing ?: newDevice(p)).copy(
                    adb = true,
                    host = p.host,
                    name = existing?.name ?: name ?: p.name,
                    model = p.model ?: backend.model ?: existing?.model,
                    uuid = p.uuid ?: existing?.uuid,
                    lastUsed = System.currentTimeMillis(),
                )
                finishPairing(device)
            } catch (e: TvException) {
                _pairing.update { it?.copy(step = PairStep.FAILED, error = e.message) }
            } finally {
                backend.dispose()
            }
        }
    }

    fun connectAdb() = connectAdbForPairing()

    /** Whether the phone's hardware volume keys should be sent to the TV right now. */
    fun capturesVolumeKeys(): Boolean =
        settings.value.volumeKeys && _screen.value == Screen.Remote && session != null

    private fun newDevice(p: PairingState) = SavedDevice(
        id = UUID.randomUUID().toString(),
        name = p.name,
        host = p.host,
        model = p.model,
        uuid = p.uuid,
    )

    private fun finishPairing(device: SavedDevice) {
        store.upsert(device)
        _pairing.value = null
        pairClient = null
        selectDevice(device.id)
        emit("Connected to ${device.name}")
    }

    fun cancelPairing() {
        pairJob?.cancel()
        _pairing.value = null
        pairClient = null
        _screen.value = if (session != null) Screen.Remote else Screen.Devices
    }

    // ------------------------------------------------------------------ devices

    fun selectDevice(id: String) {
        val device = store.device(id) ?: return
        store.upsert(device.copy(lastUsed = System.currentTimeMillis()))
        store.activeDeviceId = id
        _activeId.value = id
        _apps.value = AppsState()
        _screen.value = Screen.Remote
        connect(store.device(id)!!)
    }

    fun renameDevice(id: String, name: String) {
        val d = store.device(id) ?: return
        val clean = name.trim().take(40)
        if (clean.isNotEmpty()) store.upsert(d.copy(name = clean))
    }

    fun forgetDevice(id: String) {
        store.remove(id)
        if (_activeId.value == id) {
            closeSession()
            _activeId.value = null
            _conn.value = ConnState.Idle
            val next = devices.value.firstOrNull()
            if (next != null) selectDevice(next.id) else navigate(Screen.Devices)
        }
    }

    fun reconnect() {
        store.device(_activeId.value)?.let { connect(it) }
    }

    private fun connect(device: SavedDevice) {
        connectJob?.cancel()
        closeSession()
        val s = TvSession(device, adbKey = { app.adbKey })
        session = s
        _conn.value = ConnState.Connecting
        connectJob = viewModelScope.launch {
            try {
                val links = s.connect(onAdbApprovalNeeded = { _conn.value = ConnState.ApproveOnTv })
                if (session === s) {
                    _conn.value = ConnState.Connected(links.builtIn, links.adb)
                    startKeepAlive()
                }
            } catch (e: TvException) {
                if (session === s) {
                    _conn.value = ConnState.Failed(e.kind, e.message ?: "Couldn't connect.")
                    // If the TV changed IP address, discovery will find it by UUID and reconnect.
                    if (e.kind == FailureKind.UNREACHABLE && device.uuid != null) startScan()
                }
            }
        }
    }

    private fun closeSession() {
        keepAliveJob?.cancel()
        session?.close()
        session = null
    }

    /** The TV's remote service idles out; a light DIAL ping keeps the first press snappy. */
    private fun startKeepAlive() {
        keepAliveJob?.cancel()
        val client = session?.builtIn ?: return
        if (!inForeground) return
        keepAliveJob = viewModelScope.launch {
            while (isActive) {
                delay(60_000)
                client.wake()
            }
        }
    }

    // ------------------------------------------------------------------ commands

    fun press(key: RemoteKey, repeat: Boolean = false) {
        enqueue(dropIfBusy = repeat) { it.press(key) }
    }

    fun sendText(text: String) {
        if (text.isEmpty()) return
        enqueue { it.sendText(text) }
    }

    fun launchApp(app: TvApp) {
        enqueue { it.launchApp(app.packageName) }
    }

    fun openTvSettings() {
        enqueue { it.openTvSettings() }
    }

    private fun enqueue(dropIfBusy: Boolean = false, block: suspend (TvSession) -> Unit) {
        if (session == null) {
            emit("Not connected to a TV yet.")
            return
        }
        if (dropIfBusy && pending.get() > 0) return
        pending.incrementAndGet()
        if (commands.trySend(Command(SystemClock.uptimeMillis(), block)).isFailure) pending.decrementAndGet()
    }

    private suspend fun runCommands() {
        for (cmd in commands) {
            try {
                // Stale presses (the TV was slow) are worse than dropped ones.
                if (SystemClock.uptimeMillis() - cmd.queuedAt > STALE_MS) continue
                val s = session ?: continue
                try {
                    cmd.block(s)
                    if (_conn.value is ConnState.Failed && session === s) {
                        _conn.value = ConnState.Connected(s.builtInUp, s.adbUp)
                    }
                } catch (e: TvException) {
                    handleCommandError(s, e)
                } catch (e: Exception) {
                    emit(e.message ?: "Something went wrong.")
                }
            } finally {
                pending.decrementAndGet()
            }
        }
    }

    private fun handleCommandError(s: TvSession, e: TvException) {
        if (session !== s) return
        when (e.kind) {
            FailureKind.UNREACHABLE, FailureKind.NOT_PAIRED ->
                _conn.value = ConnState.Failed(e.kind, e.message ?: "Lost connection.")
            FailureKind.UNSUPPORTED, FailureKind.FAILED -> emit(e.message ?: "The TV didn't accept that.")
        }
    }

    // ------------------------------------------------------------------ apps

    fun loadApps(force: Boolean = false) {
        val s = session ?: return
        val current = _apps.value
        // A fallback list is retried next time; a real list from the TV is kept until refreshed.
        if (!force && (current.loading || (current.loadedFor == s.device.id && current.fromTv))) return
        _apps.value = current.copy(loading = true)
        viewModelScope.launch {
            val list = runCatching { s.apps() }.getOrDefault(emptyList())
            if (session !== s) return@launch
            _apps.value = if (list.isNotEmpty()) {
                AppsState(loading = false, apps = list, fromTv = true, loadedFor = s.device.id)
            } else {
                AppsState(loading = false, apps = KnownApps.fallback, fromTv = false, loadedFor = s.device.id)
            }
        }
    }

    fun togglePinned(packageName: String) {
        store.updateSettings { s ->
            val pins = s.pinnedApps.toMutableList()
            if (!pins.remove(packageName)) pins.add(0, packageName)
            s.copy(pinnedApps = pins.take(12))
        }
    }

    fun addCustomApp(packageName: String) {
        val pkg = packageName.trim()
        if (!Regex("^[A-Za-z0-9_]+(\\.[A-Za-z0-9_]+)+$").matches(pkg)) {
            emit("Package names look like com.example.app")
            return
        }
        if (pkg !in settings.value.pinnedApps) togglePinned(pkg)
    }

    // ------------------------------------------------------------------ settings

    fun updateSettings(transform: (Settings) -> Settings) = store.updateSettings(transform)

    private fun emit(message: String) {
        _messages.tryEmit(message)
    }

    override fun onCleared() {
        closeSession()
        commands.close()
    }

    private companion object {
        const val STALE_MS = 2_500L
        val HOST_RE = Regex("^((25[0-5]|2[0-4]\\d|1?\\d?\\d)\\.){3}(25[0-5]|2[0-4]\\d|1?\\d?\\d)$|^[A-Za-z0-9.-]+\\.local$")
    }
}
