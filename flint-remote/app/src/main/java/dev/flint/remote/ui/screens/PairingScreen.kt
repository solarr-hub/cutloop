package dev.flint.remote.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Tv
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.flint.remote.ui.PairMethod
import dev.flint.remote.ui.PairStep
import dev.flint.remote.ui.PairingState
import dev.flint.remote.ui.RemoteViewModel
import dev.flint.remote.ui.theme.TechLabel

@Composable
fun PairingScreen(vm: RemoteViewModel, contentPadding: PaddingValues) {
    val state by vm.pairing.collectAsStateWithLifecycle()
    val p = state ?: return

    Column(
        Modifier
            .fillMaxSize()
            .padding(contentPadding)
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 24.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
            IconButton(onClick = vm::cancelPairing, modifier = Modifier.padding(start = 0.dp)) {
                Icon(Icons.AutoMirrored.Rounded.ArrowBack, "Cancel")
            }
        }
        Spacer(Modifier.height(8.dp))
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(
                Modifier
                    .size(52.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .background(MaterialTheme.colorScheme.primaryContainer),
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Rounded.Tv, null, tint = MaterialTheme.colorScheme.onPrimaryContainer)
            }
            Spacer(Modifier.width(14.dp))
            Column {
                Text(p.name, style = MaterialTheme.typography.headlineSmall)
                Text(
                    listOfNotNull(p.host, p.model).joinToString(" · "),
                    style = TechLabel,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        Spacer(Modifier.height(28.dp))

        when (p.method) {
            PairMethod.PIN -> PinFlow(vm, p)
            PairMethod.ADB -> AdbFlow(vm, p)
        }
        Spacer(Modifier.height(32.dp))
    }
}

@Composable
private fun PinFlow(vm: RemoteViewModel, p: PairingState) {
    when (p.step) {
        PairStep.REQUESTING_PIN -> Busy("Asking your TV for a pairing code…")
        PairStep.ENTER_PIN, PairStep.VERIFYING -> {
            Text("Enter the code on your TV", style = MaterialTheme.typography.titleLarge)
            Spacer(Modifier.height(6.dp))
            Text(
                "A 4-digit code should be showing on the TV screen now.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(24.dp))
            PinInput(
                enabled = p.step == PairStep.ENTER_PIN,
                error = p.error,
                onComplete = vm::submitPin,
            )
            Spacer(Modifier.height(16.dp))
            if (p.step == PairStep.VERIFYING) {
                Busy("Checking…")
            } else {
                p.error?.let {
                    Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
                    Spacer(Modifier.height(8.dp))
                }
                TextButton(onClick = vm::requestPin) { Text("No code? Show a new one") }
            }
        }
        PairStep.FAILED -> {
            ErrorCard(p.error ?: "Pairing failed.")
            Spacer(Modifier.height(20.dp))
            Button(onClick = vm::requestPin, modifier = Modifier.fillMaxWidth()) { Text("Try again") }
            Spacer(Modifier.height(8.dp))
            OutlinedButton(onClick = { vm.switchPairMethod(PairMethod.ADB) }, modifier = Modifier.fillMaxWidth()) {
                Text("Use Developer mode instead")
            }
        }
        else -> Unit
    }
    Spacer(Modifier.height(28.dp))
    Hint(
        "Works with Fire TV Sticks, Cubes and Fire TV smart TVs on Fire OS. Nothing to install on the TV, " +
            "no developer settings needed.",
    )
}

@Composable
private fun AdbFlow(vm: RemoteViewModel, p: PairingState) {
    Text("Developer mode (ADB)", style = MaterialTheme.typography.titleLarge)
    Spacer(Modifier.height(6.dp))
    Text(
        "Adds volume and mute over HDMI-CEC, the full list of installed apps, and every remote key. " +
            "You can use it on its own or alongside PIN pairing.",
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    Spacer(Modifier.height(20.dp))
    when (p.step) {
        PairStep.ADB_INSTRUCTIONS, PairStep.FAILED -> {
            p.error?.let {
                ErrorCard(it)
                Spacer(Modifier.height(16.dp))
            }
            Step(1, "On the TV, open Settings → My Fire TV → About, then click your device name 7 times until it says you're a developer.")
            Step(2, "Go back to My Fire TV → Developer options and turn on ADB debugging.")
            Step(3, "Tap Connect below. On the TV, tick “Always allow from this computer” and choose OK.")
            Spacer(Modifier.height(20.dp))
            Button(onClick = vm::connectAdb, modifier = Modifier.fillMaxWidth()) { Text("Connect") }
            if (p.existingId == null) {
                Spacer(Modifier.height(8.dp))
                OutlinedButton(onClick = { vm.switchPairMethod(PairMethod.PIN) }, modifier = Modifier.fillMaxWidth()) {
                    Text("Use PIN pairing instead")
                }
            }
        }
        PairStep.ADB_CONNECTING -> Busy("Connecting to ${p.host}:5555…")
        PairStep.ADB_APPROVE -> {
            Surface(
                shape = RoundedCornerShape(24.dp),
                color = MaterialTheme.colorScheme.primaryContainer,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(Modifier.padding(20.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(
                        Icons.Rounded.Tv,
                        null,
                        modifier = Modifier.size(40.dp),
                        tint = MaterialTheme.colorScheme.onPrimaryContainer,
                    )
                    Spacer(Modifier.height(10.dp))
                    Text(
                        "Look at your TV",
                        style = MaterialTheme.typography.titleLarge,
                        color = MaterialTheme.colorScheme.onPrimaryContainer,
                    )
                    Spacer(Modifier.height(6.dp))
                    Text(
                        "It's asking “Allow USB debugging?”. Tick “Always allow from this computer”, then choose OK " +
                            "with your TV's remote.",
                        textAlign = TextAlign.Center,
                        color = MaterialTheme.colorScheme.onPrimaryContainer,
                    )
                    Spacer(Modifier.height(14.dp))
                    CircularProgressIndicator(Modifier.size(28.dp), strokeWidth = 3.dp)
                }
            }
        }
        else -> Unit
    }
}

@Composable
private fun PinInput(enabled: Boolean, error: String?, onComplete: (String) -> Unit) {
    var value by remember { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    LaunchedEffect(enabled) { if (enabled) focus.requestFocus() }
    LaunchedEffect(error) { if (error != null) value = "" }

    BasicTextField(
        value = value,
        onValueChange = { new ->
            val digits = new.filter { it.isDigit() }.take(4)
            value = digits
            if (digits.length == 4) onComplete(digits)
        },
        enabled = enabled,
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword),
        modifier = Modifier.focusRequester(focus),
        decorationBox = {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                repeat(4) { i ->
                    val ch = value.getOrNull(i)
                    val active = enabled && i == value.length
                    Box(
                        Modifier
                            .size(width = 62.dp, height = 72.dp)
                            .clip(RoundedCornerShape(18.dp))
                            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                            .border(
                                width = if (active) 2.dp else 1.dp,
                                color = when {
                                    error != null -> MaterialTheme.colorScheme.error
                                    active -> MaterialTheme.colorScheme.primary
                                    else -> MaterialTheme.colorScheme.outlineVariant
                                },
                                shape = RoundedCornerShape(18.dp),
                            ),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(ch?.toString() ?: "", fontSize = 30.sp, style = MaterialTheme.typography.headlineMedium)
                    }
                }
            }
        },
    )
}

@Composable
private fun Busy(text: String) {
    Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(vertical = 8.dp)) {
        CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.5.dp)
        Spacer(Modifier.width(14.dp))
        Text(text, style = MaterialTheme.typography.bodyLarge)
    }
}

@Composable
private fun ErrorCard(text: String) {
    Surface(shape = RoundedCornerShape(18.dp), color = MaterialTheme.colorScheme.errorContainer) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.Top) {
            Icon(Icons.Rounded.ErrorOutline, null, tint = MaterialTheme.colorScheme.onErrorContainer)
            Spacer(Modifier.width(12.dp))
            Text(text, color = MaterialTheme.colorScheme.onErrorContainer, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun Step(n: Int, text: String) {
    Row(Modifier.padding(vertical = 8.dp), verticalAlignment = Alignment.Top) {
        Box(
            Modifier
                .size(28.dp)
                .clip(CircleShape)
                .background(MaterialTheme.colorScheme.primary),
            contentAlignment = Alignment.Center,
        ) {
            Text("$n", color = MaterialTheme.colorScheme.onPrimary, style = MaterialTheme.typography.labelLarge)
        }
        Spacer(Modifier.width(14.dp))
        Text(text, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.padding(top = 2.dp))
    }
}

@Composable
private fun Hint(text: String) {
    Row(verticalAlignment = Alignment.Top) {
        Icon(
            Icons.Rounded.CheckCircle,
            null,
            tint = MaterialTheme.colorScheme.primary,
            modifier = Modifier.size(18.dp).padding(top = 2.dp),
        )
        Spacer(Modifier.width(10.dp))
        Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}
