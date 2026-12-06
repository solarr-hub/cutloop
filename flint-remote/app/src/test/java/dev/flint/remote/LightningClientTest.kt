package dev.flint.remote

import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.TvException
import dev.flint.remote.net.lightning.LightningClient
import kotlinx.coroutines.runBlocking
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.util.Collections
import java.util.concurrent.TimeUnit

class LightningClientTest {
    private val server = MockWebServer()
    private val requests = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private var route: (RecordedRequest) -> MockResponse = { MockResponse().setBody("""{"description":"OK"}""") }
    private val http = OkHttpClient.Builder().readTimeout(2, TimeUnit.SECONDS).build()

    init {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                requests += request
                return route(request)
            }
        }
        server.start()
    }

    @After
    fun tearDown() = server.shutdown()

    private fun client(token: String? = "tok123", apiPort: Int = server.port) = LightningClient(
        host = "127.0.0.1",
        token = token,
        http = http,
        plain = http,
        apiPort = apiPort,
        dialPort = server.port,
        scheme = "http",
    )

    private fun paths() = requests.map { "${it.method} ${it.path}" }

    @Test
    fun pairingFlowReturnsTokenFromDescription() = runBlocking {
        route = { r ->
            when (r.path) {
                "/v1/FireTV/pin/verify" -> MockResponse().setBody("""{"description":"Wj9PP8I"}""")
                else -> MockResponse().setBody("""{"description":"OK"}""")
            }
        }
        val c = client(token = null)
        c.showPin("Flint Remote (Pixel)")
        val token = c.verifyPin("1234")
        assertEquals("Wj9PP8I", token)
        assertEquals("Wj9PP8I", c.token)

        assertEquals(
            listOf("POST /apps/FireTVRemote", "POST /v1/FireTV/pin/display", "POST /v1/FireTV/pin/verify"),
            paths(),
        )
        val display = requests[1]
        assertEquals("0987654321", display.getHeader("x-api-key"))
        assertNull("pairing calls must not send a token", display.getHeader("x-client-token"))
        assertEquals("""{"friendlyName":"Flint Remote (Pixel)"}""", display.body.readUtf8())
        assertEquals("""{"pin":"1234"}""", requests[2].body.readUtf8())
    }

    @Test
    fun wrongPinGivesNull() = runBlocking {
        route = { MockResponse().setBody("""{"description":""}""") }
        assertNull(client(token = null).verifyPin("0000"))
    }

    @Test
    fun keysCarryTokenAndAction() = runBlocking {
        client().key("dpad_up")
        val r = requests.single()
        assertEquals("POST /v1/FireTV?action=dpad_up", "${r.method} ${r.path}")
        assertEquals("tok123", r.getHeader("x-client-token"))
        assertEquals("0987654321", r.getHeader("x-api-key"))
    }

    @Test
    fun rejectedTokenIsNotPaired() = runBlocking {
        route = { MockResponse().setResponseCode(401) }
        try {
            client().key("home")
            fail()
        } catch (e: TvException) {
            assertEquals(FailureKind.NOT_PAIRED, e.kind)
        }
    }

    @Test
    fun unsupportedActionIsReportedAsSuch() = runBlocking {
        route = { MockResponse().setResponseCode(400).setBody("""{"description":"Bad arguments supplied. Please check inputs."}""") }
        try {
            client().key("volume_up")
            fail()
        } catch (e: TvException) {
            assertEquals(FailureKind.UNSUPPORTED, e.kind)
        }
    }

    @Test
    fun scanTriesBodyShapesAndRemembersTheWorkingOne() = runBlocking {
        route = { r ->
            val body = r.body.clone().readUtf8()
            if (body.contains("\"backward\"") && body.contains("durationInSeconds")) {
                MockResponse().setBody("""{"description":"OK"}""")
            } else {
                MockResponse().setBody("""{"description":"Bad arguments supplied. Please check inputs."}""")
            }
        }
        val c = client()
        c.scan(forward = false)
        assertEquals(2, requests.size) // "back" rejected, "backward"+duration accepted
        requests.clear()
        c.scan(forward = false)
        assertEquals(1, requests.size) // goes straight to the shape that worked
        assertEquals("application/json; charset=utf-8", requests.single().getHeader("Content-Type"))
    }

    @Test
    fun textFallsBackToLegacyRoute() = runBlocking {
        route = { r ->
            if (r.path == "/v1/FireTV/keyboard") MockResponse().setResponseCode(404) else MockResponse().setBody("{}")
        }
        val c = client()
        c.sendText("stranger things")
        assertEquals(listOf("POST /v1/FireTV/keyboard", "POST /v1/FireTV/text"), paths())
        assertEquals("""{"text":"stranger things"}""", requests[1].body.readUtf8())
        requests.clear()
        c.sendText("again")
        assertEquals(listOf("POST /v1/FireTV/text"), paths())
    }

    @Test
    fun unreachableServiceIsWokenThenReported() = runBlocking {
        val closed = java.net.ServerSocket(0).use { it.localPort }
        try {
            client(apiPort = closed).key("select")
            fail()
        } catch (e: TvException) {
            assertEquals(FailureKind.UNREACHABLE, e.kind)
        }
        assertTrue("should try a DIAL wake", paths().contains("POST /apps/FireTVRemote"))
    }

    @Test
    fun parsesAppListsOfVariousShapes() {
        val a = LightningClient.parseApps(
            """{"apps":[{"packageName":"com.netflix.ninja","name":"Netflix","iconArtSmallUri":"https://x/y.png"},
               {"packageName":"bad pkg","name":"Nope"}]}""",
        )
        assertEquals(1, a.size)
        assertEquals("Netflix", a[0].name)
        assertEquals("https://x/y.png", a[0].iconUrl)

        val b = LightningClient.parseApps("""[{"appId":"com.hulu.plus","displayName":"Hulu"}]""")
        assertEquals("com.hulu.plus", b.single().packageName)

        val c = LightningClient.parseApps("""{"result":{"data":[{"package":"org.xbmc.kodi"}]}}""")
        assertEquals("org.xbmc.kodi", c.single().name) // falls back to package as name

        assertTrue(LightningClient.parseApps("not json").isEmpty())
    }

    @Test
    fun tokenParsing() {
        assertEquals("abc123", LightningClient.parseToken("""{"description":"abc123"}"""))
        assertNull(LightningClient.parseToken("""{"description":""}"""))
        assertNull(LightningClient.parseToken("""{"description":"Invalid PIN"}"""))
        assertNull(LightningClient.parseToken("""garbage"""))
    }
}
