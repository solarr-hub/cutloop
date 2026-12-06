package dev.flint.remote

import dev.flint.remote.data.SavedDevice
import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.RemoteKey
import dev.flint.remote.net.TvException
import dev.flint.remote.net.TvSession
import dev.flint.remote.net.adb.AdbBackend
import dev.flint.remote.net.adb.AdbKey
import dev.flint.remote.net.lightning.LightningClient
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.util.Collections

/** The hybrid routing: built-in service for speed, ADB for what it can't do. */
class TvSessionTest {
    private val server = MockWebServer()
    private val paths = Collections.synchronizedList(mutableListOf<String>())
    private val adbd = FakeAdbd()
    private val key = AdbKey.generate()

    init {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                paths += request.path!!
                return when {
                    request.path!!.contains("volume") -> MockResponse().setResponseCode(404)
                    else -> MockResponse().setBody("""{"description":"OK"}""")
                }
            }
        }
        server.start()
    }

    @After
    fun tearDown() {
        server.shutdown()
        adbd.close()
    }

    private fun session(withAdb: Boolean): TvSession {
        val device = SavedDevice(id = "1", name = "Den", host = "127.0.0.1", token = "t", adb = withAdb)
        return TvSession(
            device,
            adbKey = { key },
            builtInFactory = {
                LightningClient("127.0.0.1", "t", OkHttpClient(), OkHttpClient(), server.port, server.port, "http")
            },
            adbFactory = { d -> if (d.adb) AdbBackend("127.0.0.1", key, adbd.port) else null },
        )
    }

    @Test
    fun navigationUsesBuiltInService() = runBlocking {
        val s = session(withAdb = true)
        s.connect()
        s.press(RemoteKey.UP)
        s.press(RemoteKey.PLAY_PAUSE)
        assertTrue(paths.contains("/v1/FireTV?action=dpad_up"))
        assertTrue(paths.contains("/v1/media?action=play"))
        assertTrue(adbd.shellInput.none { it.contains("keyevent 19") })
        s.close()
    }

    @Test
    fun volumePrefersAdbWhenAvailable() = runBlocking {
        val s = session(withAdb = true)
        s.connect()
        s.press(RemoteKey.VOLUME_UP)
        repeat(50) { if (adbd.shellInput.isEmpty()) delay(20) }
        assertTrue(adbd.shellInput.joinToString("").contains("input keyevent 24"))
        assertTrue(paths.none { it.contains("volume") })
        s.close()
    }

    @Test
    fun volumeWithoutAdbExplainsWhatsNeededAndStopsAsking() = runBlocking {
        val s = session(withAdb = false)
        s.connect()
        try {
            s.press(RemoteKey.VOLUME_UP)
            fail()
        } catch (e: TvException) {
            assertEquals(FailureKind.UNSUPPORTED, e.kind)
            assertTrue(e.message!!.contains("Developer mode"))
        }
        val before = paths.size
        try {
            s.press(RemoteKey.VOLUME_UP)
            fail()
        } catch (e: TvException) {
            assertEquals(FailureKind.UNSUPPORTED, e.kind)
        }
        assertEquals("no second network attempt once known unsupported", before, paths.size)
    }

    @Test
    fun connectSucceedsIfOnlyOneLinkWorks() = runBlocking {
        adbd.close() // ADB down, built-in fine
        val s = session(withAdb = true)
        val status = s.connect()
        assertTrue(status.builtIn)
        assertTrue(!status.adb)
        s.close()
    }
}
