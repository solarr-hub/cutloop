package dev.flint.remote.ui.screens

import android.os.Build
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.flint.remote.BuildConfig
import dev.flint.remote.data.InputMode
import dev.flint.remote.data.ThemeMode
import dev.flint.remote.ui.ConnState
import dev.flint.remote.ui.RemoteViewModel
import dev.flint.remote.ui.Screen

@Composable
fun SettingsScreen(vm: RemoteViewModel, contentPadding: PaddingValues) {
    val s by vm.settings.collectAsStateWithLifecycle()
    val conn by vm.conn.collectAsStateWithLifecycle()

    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(
            start = 20.dp,
            end = 20.dp,
            top = contentPadding.calculateTopPadding() + 8.dp,
            bottom = contentPadding.calculateBottomPadding() + 32.dp,
        ),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { vm.back() }) { Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Back") }
                Text("Settings", style = MaterialTheme.typography.headlineMedium)
            }
            Spacer(Modifier.height(12.dp))
        }

        item {
            Group("Remote") {
                ToggleRow("Haptic feedback", "A light tap on every press", s.haptics) { v ->
                    vm.updateSettings { it.copy(haptics = v) }
                }
                Divider()
                ToggleRow("Phone volume buttons", "Control TV volume while the remote is open", s.volumeKeys) { v ->
                    vm.updateSettings { it.copy(volumeKeys = v) }
                }
                Divider()
                ToggleRow("Keep screen on", "Don't let the phone sleep while the remote is open", s.keepScreenOn) { v ->
                    vm.updateSettings { it.copy(keepScreenOn = v) }
                }
                Divider()
                Column(Modifier.padding(16.dp)) {
                    Text("Default control", style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.height(10.dp))
                    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                        SegmentedButton(
                            selected = s.inputMode == InputMode.DPAD,
                            onClick = { vm.updateSettings { it.copy(inputMode = InputMode.DPAD) } },
                            shape = SegmentedButtonDefaults.itemShape(0, 2),
                            label = { Text("D-pad") },
                        )
                        SegmentedButton(
                            selected = s.inputMode == InputMode.TOUCHPAD,
                            onClick = { vm.updateSettings { it.copy(inputMode = InputMode.TOUCHPAD) } },
                            shape = SegmentedButtonDefaults.itemShape(1, 2),
                            label = { Text("Swipe pad") },
                        )
                    }
                }
                Divider()
                Column(Modifier.padding(16.dp)) {
                    Text("Swipe sensitivity", style = MaterialTheme.typography.titleMedium)
                    Text(
                        "How far you swipe for each step on the swipe pad",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    // Slider runs low → high sensitivity, i.e. long → short distance per step.
                    Slider(
                        value = (MAX_STEP + MIN_STEP - s.swipeStepDp).toFloat(),
                        onValueChange = { v ->
                            vm.updateSettings { it.copy(swipeStepDp = (MAX_STEP + MIN_STEP - v.toInt())) }
                        },
                        valueRange = MIN_STEP.toFloat()..MAX_STEP.toFloat(),
                    )
                }
            }
        }

        item {
            Group("Appearance") {
                Column(Modifier.padding(16.dp)) {
                    Text("Theme", style = MaterialTheme.typography.titleMedium)
                    Spacer(Modifier.height(10.dp))
                    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                        ThemeMode.entries.forEachIndexed { i, mode ->
                            SegmentedButton(
                                selected = s.theme == mode,
                                onClick = { vm.updateSettings { it.copy(theme = mode) } },
                                shape = SegmentedButtonDefaults.itemShape(i, ThemeMode.entries.size),
                                label = {
                                    Text(
                                        when (mode) {
                                            ThemeMode.SYSTEM -> "System"
                                            ThemeMode.DARK -> "Dark"
                                            ThemeMode.LIGHT -> "Light"
                                        },
                                    )
                                },
                            )
                        }
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    Divider()
                    ToggleRow("Wallpaper colours", "Use Material You colours instead of Ember", s.dynamicColor) { v ->
                        vm.updateSettings { it.copy(dynamicColor = v) }
                    }
                }
            }
        }

        item {
            Group("TV") {
                LinkRow("Manage TVs", "Pair, rename, add Developer mode, forget") { vm.navigate(Screen.Devices) }
                if ((conn as? ConnState.Connected)?.adb == true) {
                    Divider()
                    LinkRow("Open Fire TV settings", "Jump straight to Settings on the TV") { vm.openTvSettings() }
                }
            }
        }

        item {
            Surface(
                shape = RoundedCornerShape(22.dp),
                color = MaterialTheme.colorScheme.surfaceContainer,
                modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
            ) {
                Row(Modifier.padding(16.dp), verticalAlignment = Alignment.Top) {
                    Icon(Icons.Rounded.Lock, null, tint = MaterialTheme.colorScheme.primary)
                    Spacer(Modifier.width(14.dp))
                    Column {
                        Text("Flint Remote ${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.titleMedium)
                        Spacer(Modifier.height(4.dp))
                        Text(
                            "No ads. No tracking. No account. Flint talks only to your TV on your own network, " +
                                "and pairing details never leave this phone.\n\nNot affiliated with Amazon. " +
                                "Fire TV is a trademark of Amazon.com, Inc. or its affiliates.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
        }
    }
}

private const val MIN_STEP = 32
private const val MAX_STEP = 96

@Composable
private fun Group(title: String, content: @Composable () -> Unit) {
    Text(
        title,
        style = MaterialTheme.typography.labelLarge,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 4.dp, top = 12.dp, bottom = 8.dp),
    )
    Surface(
        shape = RoundedCornerShape(22.dp),
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column { content() }
    }
}

@Composable
private fun Divider() = HorizontalDivider(
    color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f),
    modifier = Modifier.padding(horizontal = 16.dp),
)

@Composable
private fun ToggleRow(title: String, subtitle: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clickable { onChange(!checked) }
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Spacer(Modifier.width(12.dp))
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

@Composable
private fun LinkRow(title: String, subtitle: String, onClick: () -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Text(subtitle, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
