package dev.flint.remote.ui.screens

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.DeveloperMode
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.Pin
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Tv
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.flint.remote.data.DiscoveredTv
import dev.flint.remote.data.SavedDevice
import dev.flint.remote.ui.PairMethod
import dev.flint.remote.ui.RemoteViewModel
import dev.flint.remote.ui.Screen
import dev.flint.remote.ui.theme.TechLabel

@Composable
fun DevicesScreen(vm: RemoteViewModel, contentPadding: PaddingValues) {
    val saved by vm.devices.collectAsStateWithLifecycle()
    val found by vm.discovered.collectAsStateWithLifecycle()
    val scanning by vm.scanning.collectAsStateWithLifecycle()
    val activeId by vm.activeId.collectAsStateWithLifecycle()
    var manual by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf<SavedDevice?>(null) }
    var forgetting by remember { mutableStateOf<SavedDevice?>(null) }

    val savedHosts = saved.map { it.host }.toSet()
    val savedUuids = saved.mapNotNull { it.uuid }.toSet()
    val newTvs = found.filter { it.host !in savedHosts && (it.uuid == null || it.uuid !in savedUuids) }

    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(
            start = 20.dp,
            end = 20.dp,
            top = contentPadding.calculateTopPadding() + 8.dp,
            bottom = contentPadding.calculateBottomPadding() + 24.dp,
        ),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (activeId != null) {
                    IconButton(onClick = { vm.back() }) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                }
                Column(Modifier.weight(1f).padding(start = if (activeId != null) 0.dp else 4.dp)) {
                    Text(
                        if (saved.isEmpty()) "Let's find your TV" else "Your TVs",
                        style = MaterialTheme.typography.headlineMedium,
                    )
                }
                IconButton(onClick = { vm.navigate(Screen.Settings) }) { Icon(Icons.Rounded.Settings, "Settings") }
            }
        }

        if (saved.isEmpty()) {
            item { Hero() }
        }

        if (saved.isNotEmpty()) {
            item { SectionTitle("Paired") }
            items(saved, key = { it.id }) { d ->
                SavedDeviceCard(
                    device = d,
                    active = d.id == activeId,
                    onOpen = { vm.selectDevice(d.id) },
                    onRename = { renaming = d },
                    onAddMethod = { method ->
                        vm.beginPairing(DiscoveredTv(d.host, d.name, d.model, d.uuid, "saved"), method)
                    },
                    onForget = { forgetting = d },
                )
            }
        }

        item {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
                SectionTitle("On this Wi-Fi", Modifier.weight(1f))
                if (!scanning) {
                    TextButton(onClick = vm::startScan) {
                        Icon(Icons.Rounded.Refresh, null, Modifier.size(18.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("Scan again")
                    }
                }
            }
            if (scanning) {
                LinearProgressIndicator(
                    Modifier
                        .fillMaxWidth()
                        .padding(top = 4.dp)
                        .clip(RoundedCornerShape(50)),
                )
            }
        }

        items(newTvs, key = { "found-" + it.host }) { tv ->
            FoundCard(tv, onPair = { vm.beginPairing(tv, PairMethod.PIN) })
        }

        if (newTvs.isEmpty()) {
            item {
                Text(
                    if (scanning) "Looking for Fire TVs…"
                    else if (saved.isEmpty()) "No Fire TV found yet. Make sure it's switched on and on the same " +
                        "Wi-Fi as this phone (not a guest network), then scan again."
                    else "No other Fire TVs found.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(vertical = 8.dp, horizontal = 4.dp),
                )
            }
        }

        item {
            OutlinedButton(onClick = { manual = true }, modifier = Modifier.fillMaxWidth().padding(top = 4.dp)) {
                Icon(Icons.Rounded.Add, null, Modifier.size(18.dp))
                Spacer(Modifier.width(8.dp))
                Text("Enter IP address")
            }
        }
    }

    if (manual) {
        ManualDialog(
            onDismiss = { manual = false },
            onConnect = { host, method ->
                manual = false
                vm.beginManual(host, method)
            },
        )
    }
    renaming?.let { d ->
        var name by remember(d.id) { mutableStateOf(d.name) }
        AlertDialog(
            onDismissRequest = { renaming = null },
            title = { Text("Rename TV") },
            text = { OutlinedTextField(value = name, onValueChange = { name = it.take(40) }, singleLine = true) },
            confirmButton = {
                TextButton(onClick = { vm.renameDevice(d.id, name); renaming = null }) { Text("Save") }
            },
            dismissButton = { TextButton(onClick = { renaming = null }) { Text("Cancel") } },
        )
    }
    forgetting?.let { d ->
        AlertDialog(
            onDismissRequest = { forgetting = null },
            title = { Text("Forget ${d.name}?") },
            text = { Text("You'll need to pair again to control it from this phone.") },
            confirmButton = {
                TextButton(onClick = { vm.forgetDevice(d.id); forgetting = null }) { Text("Forget") }
            },
            dismissButton = { TextButton(onClick = { forgetting = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun Hero() {
    val pulse = rememberInfiniteTransition(label = "pulse")
    val s by pulse.animateFloat(
        initialValue = 0.85f,
        targetValue = 1.15f,
        animationSpec = infiniteRepeatable(tween(1400), RepeatMode.Reverse),
        label = "s",
    )
    Column(
        Modifier
            .fillMaxWidth()
            .padding(vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(contentAlignment = Alignment.Center, modifier = Modifier.size(140.dp)) {
            Box(
                Modifier
                    .size(120.dp)
                    .scale(s)
                    .clip(CircleShape)
                    .background(
                        Brush.radialGradient(
                            listOf(
                                MaterialTheme.colorScheme.primary.copy(alpha = 0.28f),
                                MaterialTheme.colorScheme.primary.copy(alpha = 0f),
                            ),
                        ),
                    ),
            )
            Surface(shape = CircleShape, color = MaterialTheme.colorScheme.primaryContainer, modifier = Modifier.size(76.dp)) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(Icons.Rounded.Wifi, null, tint = MaterialTheme.colorScheme.onPrimaryContainer, modifier = Modifier.size(36.dp))
                }
            }
        }
        Text(
            "Your phone becomes the remote. No ads, no account, no cloud: it talks straight to your TV over Wi-Fi.",
            style = MaterialTheme.typography.bodyLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
private fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        style = MaterialTheme.typography.labelLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = modifier.padding(start = 4.dp),
    )
}

@Composable
private fun SavedDeviceCard(
    device: SavedDevice,
    active: Boolean,
    onOpen: () -> Unit,
    onRename: () -> Unit,
    onAddMethod: (PairMethod) -> Unit,
    onForget: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    Surface(
        shape = RoundedCornerShape(22.dp),
        color = if (active) MaterialTheme.colorScheme.primaryContainer else MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth().clip(RoundedCornerShape(22.dp)).clickable(onClick = onOpen),
    ) {
        Row(Modifier.padding(start = 16.dp, top = 14.dp, bottom = 14.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            TvIcon(active)
            Spacer(Modifier.width(14.dp))
            Column(Modifier.weight(1f)) {
                Text(device.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    listOfNotNull(device.host, device.model, device.connectionLabel).joinToString(" · "),
                    style = TechLabel,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            Box {
                IconButton(onClick = { menu = true }) { Icon(Icons.Rounded.MoreVert, "More") }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(
                        text = { Text("Rename") },
                        leadingIcon = { Icon(Icons.Rounded.Edit, null) },
                        onClick = { menu = false; onRename() },
                    )
                    if (!device.adb) {
                        DropdownMenuItem(
                            text = { Text("Add Developer mode (volume, all apps)") },
                            leadingIcon = { Icon(Icons.Rounded.DeveloperMode, null) },
                            onClick = { menu = false; onAddMethod(PairMethod.ADB) },
                        )
                    }
                    DropdownMenuItem(
                        text = { Text(if (device.hasBuiltIn) "Pair again with PIN" else "Add PIN pairing (faster)") },
                        leadingIcon = { Icon(Icons.Rounded.Pin, null) },
                        onClick = { menu = false; onAddMethod(PairMethod.PIN) },
                    )
                    DropdownMenuItem(
                        text = { Text("Forget") },
                        leadingIcon = { Icon(Icons.Rounded.Delete, null) },
                        onClick = { menu = false; onForget() },
                    )
                }
            }
        }
    }
}

@Composable
private fun FoundCard(tv: DiscoveredTv, onPair: () -> Unit) {
    Surface(
        shape = RoundedCornerShape(22.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            TvIcon(false)
            Spacer(Modifier.width(14.dp))
            Column(Modifier.weight(1f)) {
                Text(tv.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    listOfNotNull(tv.host, tv.model).joinToString(" · "),
                    style = TechLabel,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            FilledTonalButton(onClick = onPair) { Text("Pair") }
        }
    }
}

@Composable
private fun TvIcon(active: Boolean) {
    Box(
        Modifier
            .size(44.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(
                if (active) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceContainerHighest,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            Icons.Rounded.Tv,
            null,
            tint = if (active) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

@Composable
private fun ManualDialog(onDismiss: () -> Unit, onConnect: (String, PairMethod) -> Unit) {
    var host by remember { mutableStateOf("") }
    var method by remember { mutableStateOf(PairMethod.PIN) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Connect by IP address") },
        text = {
            Column {
                Text(
                    "On the TV: Settings → My Fire TV → About → Network shows the IP address.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.height(12.dp))
                OutlinedTextField(
                    value = host,
                    onValueChange = { host = it.trim() },
                    singleLine = true,
                    placeholder = { Text("192.168.1.42") },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                    modifier = Modifier.fillMaxWidth(),
                )
                Spacer(Modifier.height(12.dp))
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                    SegmentedButton(
                        selected = method == PairMethod.PIN,
                        onClick = { method = PairMethod.PIN },
                        shape = SegmentedButtonDefaults.itemShape(0, 2),
                        label = { Text("PIN") },
                    )
                    SegmentedButton(
                        selected = method == PairMethod.ADB,
                        onClick = { method = PairMethod.ADB },
                        shape = SegmentedButtonDefaults.itemShape(1, 2),
                        label = { Text("Developer") },
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { onConnect(host, method) }, enabled = host.isNotBlank()) { Text("Connect") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
