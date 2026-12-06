package dev.flint.remote.ui.screens

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.rounded.Apps
import androidx.compose.material.icons.rounded.Bedtime
import androidx.compose.material.icons.rounded.Dialpad
import androidx.compose.material.icons.rounded.FastForward
import androidx.compose.material.icons.rounded.FastRewind
import androidx.compose.material.icons.rounded.Home
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.Menu
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.SettingsRemote
import androidx.compose.material.icons.rounded.TouchApp
import androidx.compose.material.icons.rounded.Tv
import androidx.compose.material.icons.rounded.WbSunny
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.flint.remote.data.InputMode
import dev.flint.remote.data.SavedDevice
import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.KnownApps
import dev.flint.remote.net.RemoteKey
import dev.flint.remote.net.TvApp
import dev.flint.remote.ui.ConnState
import dev.flint.remote.ui.PairMethod
import dev.flint.remote.ui.RemoteViewModel
import dev.flint.remote.ui.Screen
import dev.flint.remote.ui.components.DPad
import dev.flint.remote.ui.components.Haptics
import dev.flint.remote.ui.components.RemoteButton
import dev.flint.remote.ui.components.TouchPad
import dev.flint.remote.ui.components.rememberHaptics
import dev.flint.remote.ui.theme.Ember

private enum class Tab { REMOTE, APPS }

@Composable
fun RemoteScreen(vm: RemoteViewModel, contentPadding: PaddingValues) {
    val devices by vm.devices.collectAsStateWithLifecycle()
    val activeId by vm.activeId.collectAsStateWithLifecycle()
    val conn by vm.conn.collectAsStateWithLifecycle()
    val settings by vm.settings.collectAsStateWithLifecycle()
    val device = devices.firstOrNull { it.id == activeId }
    val haptics = rememberHaptics(settings.haptics)
    var tab by rememberSaveable { mutableStateOf(Tab.REMOTE) }
    var showKeyboard by remember { mutableStateOf(false) }

    Column(
        Modifier
            .fillMaxSize()
            .padding(top = contentPadding.calculateTopPadding()),
    ) {
        TopBar(
            device = device,
            devices = devices,
            conn = conn,
            onSelect = vm::selectDevice,
            onManage = { vm.navigate(Screen.Devices) },
            onSettings = { vm.navigate(Screen.Settings) },
        )
        ConnectionBanner(
            conn = conn,
            onRetry = vm::reconnect,
            onRepair = { vm.repairActive(if (device?.hasBuiltIn == true) PairMethod.PIN else PairMethod.ADB) },
            onFind = { vm.navigate(Screen.Devices) },
        )
        Box(Modifier.weight(1f).fillMaxWidth()) {
            AnimatedContent(
                targetState = tab,
                transitionSpec = { fadeIn() togetherWith fadeOut() },
                label = "tab",
            ) { t ->
                when (t) {
                    Tab.REMOTE -> RemotePanel(
                        vm = vm,
                        inputMode = settings.inputMode,
                        stepDp = settings.swipeStepDp,
                        haptics = haptics,
                        pinned = settings.pinnedApps,
                        onKeyboard = { showKeyboard = true },
                        onInputMode = { m -> vm.updateSettings { it.copy(inputMode = m) } },
                    )
                    Tab.APPS -> AppsPanel(vm = vm, haptics = haptics)
                }
            }
        }
        NavigationBar(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
            tonalElevation = 0.dp,
        ) {
            val itemColors = NavigationBarItemDefaults.colors(
                indicatorColor = MaterialTheme.colorScheme.primaryContainer,
                selectedIconColor = MaterialTheme.colorScheme.onPrimaryContainer,
            )
            NavigationBarItem(
                selected = tab == Tab.REMOTE,
                onClick = { tab = Tab.REMOTE },
                icon = { Icon(Icons.Rounded.SettingsRemote, null) },
                label = { Text("Remote") },
                colors = itemColors,
            )
            NavigationBarItem(
                selected = tab == Tab.APPS,
                onClick = { tab = Tab.APPS },
                icon = { Icon(Icons.Rounded.Apps, null) },
                label = { Text("Apps") },
                colors = itemColors,
            )
            NavigationBarItem(
                selected = false,
                onClick = { showKeyboard = true },
                icon = { Icon(Icons.Rounded.Keyboard, null) },
                label = { Text("Type") },
                colors = itemColors,
            )
        }
    }

    if (showKeyboard) {
        KeyboardSheet(
            adbAvailable = (conn as? ConnState.Connected)?.adb == true,
            onSend = vm::sendText,
            onKey = { vm.press(it) },
            onDismiss = { showKeyboard = false },
        )
    }
}

@Composable
private fun TopBar(
    device: SavedDevice?,
    devices: List<SavedDevice>,
    conn: ConnState,
    onSelect: (String) -> Unit,
    onManage: () -> Unit,
    onSettings: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    Row(
        Modifier
            .fillMaxWidth()
            .padding(start = 12.dp, end = 4.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.weight(1f)) {
            Row(
                Modifier
                    .clip(RoundedCornerShape(50))
                    .clickable { menu = true }
                    .background(MaterialTheme.colorScheme.surfaceContainer)
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                StatusDot(conn)
                Spacer(Modifier.width(10.dp))
                Column(Modifier.widthIn(max = 220.dp)) {
                    Text(
                        device?.name ?: "No TV",
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        statusText(conn),
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                    )
                }
                Spacer(Modifier.width(6.dp))
                Icon(Icons.Rounded.KeyboardArrowDown, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                devices.forEach { d ->
                    DropdownMenuItem(
                        text = {
                            Column {
                                Text(d.name, maxLines = 1)
                                Text(
                                    "${d.host} · ${d.connectionLabel}",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        },
                        leadingIcon = {
                            Icon(
                                Icons.Rounded.Tv,
                                null,
                                tint = if (d.id == device?.id) MaterialTheme.colorScheme.primary
                                else MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        },
                        onClick = {
                            menu = false
                            if (d.id != device?.id) onSelect(d.id)
                        },
                    )
                }
                DropdownMenuItem(
                    text = { Text("Add or manage TVs") },
                    leadingIcon = { Icon(Icons.Rounded.Add, null) },
                    onClick = {
                        menu = false
                        onManage()
                    },
                )
            }
        }
        IconButton(onClick = onSettings) {
            Icon(Icons.Rounded.Settings, contentDescription = "Settings")
        }
    }
}

@Composable
fun StatusDot(conn: ConnState, size: Int = 10) {
    val color = when (conn) {
        is ConnState.Connected -> Ember.Live
        ConnState.Connecting, ConnState.ApproveOnTv -> Ember.Warn
        is ConnState.Failed -> Ember.Down
        ConnState.Idle -> MaterialTheme.colorScheme.outline
    }
    Box(
        Modifier
            .size(size.dp)
            .clip(CircleShape)
            .background(color),
    )
}

private fun statusText(conn: ConnState) = when (conn) {
    is ConnState.Connected -> when {
        conn.builtIn && conn.adb -> "Connected · full control"
        conn.adb -> "Connected · developer mode"
        else -> "Connected"
    }
    ConnState.Connecting -> "Connecting…"
    ConnState.ApproveOnTv -> "Tap Allow on your TV"
    is ConnState.Failed -> when (conn.kind) {
        FailureKind.NOT_PAIRED -> "Needs pairing"
        FailureKind.UNREACHABLE -> "Can't reach TV"
        else -> "Problem connecting"
    }
    ConnState.Idle -> "Not connected"
}

@Composable
private fun ConnectionBanner(
    conn: ConnState,
    onRetry: () -> Unit,
    onRepair: () -> Unit,
    onFind: () -> Unit,
) {
    AnimatedVisibility(visible = conn is ConnState.Failed || conn == ConnState.ApproveOnTv) {
        val failed = conn as? ConnState.Failed
        Surface(
            color = if (failed != null) MaterialTheme.colorScheme.errorContainer
            else MaterialTheme.colorScheme.primaryContainer,
            shape = RoundedCornerShape(18.dp),
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
        ) {
            Column(Modifier.padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 4.dp)) {
                Text(
                    failed?.message ?: "Your TV is asking whether to allow this phone. Choose “Always allow”, then OK.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = if (failed != null) MaterialTheme.colorScheme.onErrorContainer
                    else MaterialTheme.colorScheme.onPrimaryContainer,
                )
                if (failed != null) {
                    Row(Modifier.align(Alignment.End)) {
                        if (failed.kind == FailureKind.NOT_PAIRED) {
                            TextButton(onClick = onRepair) { Text("Pair again") }
                        } else {
                            TextButton(onClick = onFind) { Text("Find TV") }
                            TextButton(onClick = onRetry) { Text("Retry") }
                        }
                    }
                } else {
                    Spacer(Modifier.height(8.dp))
                }
            }
        }
    }
}

@Composable
private fun RemotePanel(
    vm: RemoteViewModel,
    inputMode: InputMode,
    stepDp: Int,
    haptics: Haptics,
    pinned: List<String>,
    onKeyboard: () -> Unit,
    onInputMode: (InputMode) -> Unit,
) {
    val apps by vm.apps.collectAsStateWithLifecycle()
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val compact = maxHeight < 600.dp
        val btn = if (compact) 54.dp else 62.dp
        val padSize = minOf(maxWidth * 0.80f, maxHeight * if (compact) 0.42f else 0.46f, 340.dp)
        Column(
            Modifier
                .fillMaxSize()
                .padding(horizontal = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.SpaceEvenly,
        ) {
            // Power · mode switch · keyboard
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                PowerButton(vm, haptics, btn)
                Spacer(Modifier.weight(1f))
                SingleChoiceSegmentedButtonRow {
                    SegmentedButton(
                        selected = inputMode == InputMode.DPAD,
                        onClick = { onInputMode(InputMode.DPAD) },
                        shape = SegmentedButtonDefaults.itemShape(0, 2),
                        icon = { Icon(Icons.Rounded.Dialpad, null, Modifier.size(18.dp)) },
                        label = { Text("D-pad") },
                    )
                    SegmentedButton(
                        selected = inputMode == InputMode.TOUCHPAD,
                        onClick = { onInputMode(InputMode.TOUCHPAD) },
                        shape = SegmentedButtonDefaults.itemShape(1, 2),
                        icon = { Icon(Icons.Rounded.TouchApp, null, Modifier.size(18.dp)) },
                        label = { Text("Swipe") },
                    )
                }
                Spacer(Modifier.weight(1f))
                RemoteButton(Icons.Rounded.Keyboard, "Type", size = btn, showLabel = false, haptics = haptics) {
                    onKeyboard()
                }
            }

            Box(Modifier.size(padSize), contentAlignment = Alignment.Center) {
                when (inputMode) {
                    InputMode.DPAD -> DPad(Modifier.fillMaxSize(), haptics) { k, r -> vm.press(k, r) }
                    InputMode.TOUCHPAD -> TouchPad(Modifier.fillMaxSize(), stepDp, haptics) { k, r -> vm.press(k, r) }
                }
            }

            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                RemoteButton(Icons.AutoMirrored.Rounded.ArrowBack, "Back", size = btn, haptics = haptics) {
                    vm.press(RemoteKey.BACK)
                }
                RemoteButton(Icons.Rounded.Home, "Home", size = btn, haptics = haptics) { vm.press(RemoteKey.HOME) }
                RemoteButton(Icons.Rounded.Menu, "Menu", size = btn, haptics = haptics) { vm.press(RemoteKey.MENU) }
            }

            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                RemoteButton(
                    Icons.Rounded.FastRewind, "Rewind", size = btn, showLabel = false,
                    repeatable = true, haptics = haptics,
                ) { r -> vm.press(RemoteKey.REWIND, r) }
                RemoteButton(
                    Icons.Rounded.PlayArrow, "Play/Pause", size = btn + 10.dp, showLabel = false,
                    emphasized = true, haptics = haptics,
                ) { vm.press(RemoteKey.PLAY_PAUSE) }
                RemoteButton(
                    Icons.Rounded.FastForward, "Fast-forward", size = btn, showLabel = false,
                    repeatable = true, haptics = haptics,
                ) { r -> vm.press(RemoteKey.FAST_FORWARD, r) }
            }

            VolumeRocker(vm, haptics, btn)

            if (pinned.isNotEmpty()) {
                val known = apps.apps.associateBy { it.packageName }
                LazyRow(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    contentPadding = PaddingValues(horizontal = 4.dp),
                ) {
                    items(pinned) { pkg ->
                        val app = known[pkg] ?: TvApp(pkg, KnownApps.labelFor(pkg))
                        AppChip(app) {
                            haptics.tap()
                            vm.launchApp(app)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun PowerButton(vm: RemoteViewModel, haptics: Haptics, size: androidx.compose.ui.unit.Dp) {
    var open by remember { mutableStateOf(false) }
    Box {
        RemoteButton(Icons.Rounded.PowerSettingsNew, "Power", size = size, showLabel = false, haptics = haptics) {
            open = true
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = { Text("TV power on/off") },
                leadingIcon = { Icon(Icons.Rounded.PowerSettingsNew, null) },
                onClick = { open = false; vm.press(RemoteKey.POWER) },
            )
            DropdownMenuItem(
                text = { Text("Put Fire TV to sleep") },
                leadingIcon = { Icon(Icons.Rounded.Bedtime, null) },
                onClick = { open = false; vm.press(RemoteKey.SLEEP) },
            )
            DropdownMenuItem(
                text = { Text("Wake up") },
                leadingIcon = { Icon(Icons.Rounded.WbSunny, null) },
                onClick = { open = false; vm.press(RemoteKey.WAKE) },
            )
        }
    }
}

@Composable
private fun VolumeRocker(vm: RemoteViewModel, haptics: Haptics, height: androidx.compose.ui.unit.Dp) {
    Row(
        Modifier
            .clip(RoundedCornerShape(50))
            .background(MaterialTheme.colorScheme.surfaceContainer)
            .padding(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RemoteButton(
            Icons.Rounded.Remove, "Volume down", size = height - 8.dp, showLabel = false,
            repeatable = true, haptics = haptics,
        ) { r -> vm.press(RemoteKey.VOLUME_DOWN, r) }
        Spacer(Modifier.width(6.dp))
        RemoteButton(
            Icons.AutoMirrored.Rounded.VolumeOff, "Mute", size = height - 8.dp, showLabel = false,
            haptics = haptics,
        ) { vm.press(RemoteKey.MUTE) }
        Spacer(Modifier.width(6.dp))
        RemoteButton(
            Icons.Rounded.Add, "Volume up", size = height - 8.dp, showLabel = false,
            repeatable = true, haptics = haptics,
        ) { r -> vm.press(RemoteKey.VOLUME_UP, r) }
    }
}

@Composable
fun AppChip(app: TvApp, onClick: () -> Unit) {
    Row(
        Modifier
            .clip(RoundedCornerShape(50))
            .background(MaterialTheme.colorScheme.surfaceContainer)
            .clickable(onClick = onClick)
            .padding(start = 6.dp, end = 14.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        AppBadge(app, 28.dp)
        Spacer(Modifier.width(8.dp))
        Text(app.name, style = MaterialTheme.typography.labelLarge, maxLines = 1)
    }
}

/** A coloured initial in place of an app logo (no trademarked artwork bundled). */
@Composable
fun AppBadge(app: TvApp, size: androidx.compose.ui.unit.Dp) {
    val hue = (app.packageName.hashCode() and 0x7fffffff) % 360
    val bg = Color.hsl(hue.toFloat(), 0.55f, 0.42f)
    Box(
        Modifier
            .size(size)
            .clip(RoundedCornerShape(size * 0.28f))
            .background(bg),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            app.name.firstOrNull { it.isLetterOrDigit() }?.uppercase() ?: "?",
            color = Color.White,
            style = if (size > 40.dp) MaterialTheme.typography.titleLarge else MaterialTheme.typography.labelLarge,
        )
    }
}
