package dev.flint.remote

import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import dev.flint.remote.net.RemoteKey
import dev.flint.remote.net.TvSession
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch

/** Quick Settings tile: play/pause the last-used Fire TV without opening the app. */
class PlayPauseTileService : TileService() {

    private val app get() = application as FlintApp

    private fun activeDevice() = with(app.store) { device(activeDeviceId) ?: devices.value.firstOrNull() }

    override fun onStartListening() {
        val tile = qsTile ?: return
        val device = activeDevice()
        tile.state = if (device != null) Tile.STATE_INACTIVE else Tile.STATE_UNAVAILABLE
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) tile.subtitle = device?.name
        tile.updateTile()
    }

    override fun onClick() {
        val device = activeDevice() ?: return
        qsTile?.apply { state = Tile.STATE_ACTIVE; updateTile() }
        app.scope.launch(Dispatchers.IO) {
            val session = TvSession(device, adbKey = { app.adbKey })
            runCatching { session.press(RemoteKey.PLAY_PAUSE) }
            session.close()
            qsTile?.apply { state = Tile.STATE_INACTIVE; updateTile() }
        }
    }
}
