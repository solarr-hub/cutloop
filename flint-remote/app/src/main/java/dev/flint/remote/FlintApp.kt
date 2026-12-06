package dev.flint.remote

import android.app.Application
import dev.flint.remote.data.Store
import dev.flint.remote.net.adb.AdbKey
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import java.io.File

class FlintApp : Application() {
    val store: Store by lazy { Store(this) }

    /** Generated on first use (~1 s for a 2048-bit key), then loaded from private storage. */
    val adbKey: AdbKey by lazy { AdbKey.loadOrCreate(File(filesDir, "adb")) }

    /** For work that should outlive a screen, like the Quick Settings tile. */
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
}
