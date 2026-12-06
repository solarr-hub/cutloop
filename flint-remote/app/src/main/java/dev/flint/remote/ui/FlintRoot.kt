package dev.flint.remote.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.flint.remote.ui.screens.DevicesScreen
import dev.flint.remote.ui.screens.PairingScreen
import dev.flint.remote.ui.screens.RemoteScreen
import dev.flint.remote.ui.screens.SettingsScreen

@Composable
fun FlintRoot(vm: RemoteViewModel) {
    val screen by vm.screen.collectAsStateWithLifecycle()
    val activeId by vm.activeId.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }

    LaunchedEffect(Unit) {
        vm.messages.collect { msg ->
            snackbar.currentSnackbarData?.dismiss()
            snackbar.showSnackbar(msg)
        }
    }

    val canGoBack = when (screen) {
        Screen.Pairing, Screen.Settings -> true
        Screen.Devices -> activeId != null
        Screen.Remote -> false
    }
    BackHandler(enabled = canGoBack) { vm.back() }

    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        // The remote screen draws its own bottom navigation bar; keep messages above it.
        snackbarHost = {
            SnackbarHost(snackbar, Modifier.padding(bottom = if (screen == Screen.Remote) 80.dp else 0.dp))
        },
    ) { padding ->
        AnimatedContent(
            targetState = screen,
            transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(120)) },
            label = "screen",
            modifier = Modifier.fillMaxSize(),
        ) { s ->
            when (s) {
                Screen.Remote -> RemoteScreen(vm, padding)
                Screen.Devices -> DevicesScreen(vm, padding)
                Screen.Pairing -> PairingScreen(vm, padding)
                Screen.Settings -> SettingsScreen(vm, padding)
            }
        }
    }
}
