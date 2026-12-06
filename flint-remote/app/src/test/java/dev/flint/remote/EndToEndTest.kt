package dev.flint.remote

import androidx.compose.ui.test.hasSetTextAction
import androidx.lifecycle.ViewModelProvider
import dev.flint.remote.ui.PairMethod
import dev.flint.remote.ui.RemoteViewModel
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeRight
import com.github.takahirom.roborazzi.RobolectricDeviceQualifiers
import com.github.takahirom.roborazzi.captureRoboImage
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.net.InetAddress
import java.util.Collections

/**
 * Drives the real app (activity, view model, networking) against a fake Fire TV that serves
 * the built-in remote API over HTTPS with a self-signed certificate on 127.0.0.1:8080 and DIAL
 * on :8009, exactly where the app looks for them. Saves screenshots along the way.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = RobolectricDeviceQualifiers.Pixel7)
class EndToEndTest {

    @get:Rule
    val compose = createAndroidComposeRule<MainActivity>()

    private val dial = MockWebServer()
    private val api = MockWebServer()
    private val actions = Collections.synchronizedList(mutableListOf<String>())
    private var portsOk = true

    @Before
    fun startFakeTv() {
        val cert = HeldCertificate.Builder().addSubjectAlternativeName("127.0.0.1").build()
        val tls = HandshakeCertificates.Builder().heldCertificate(cert).build()
        api.useHttps(tls.sslSocketFactory(), false)
        api.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                val body = request.body.readUtf8()
                val authed = request.getHeader("x-client-token") == TOKEN
                return when {
                    path == "/v1/FireTV/pin/display" -> ok()
                    path == "/v1/FireTV/pin/verify" ->
                        ok(if (body.contains(PIN)) """{"description":"$TOKEN"}""" else """{"description":""}""")
                    !authed -> MockResponse().setResponseCode(401)
                    path == "/v1/FireTV/status" -> ok("""{"osVersion":"8.1","platformType":"AFT"}""")
                    path == "/v1/FireTV/appsV2" -> ok(APPS_JSON)
                    path.startsWith("/v1/FireTV?action=") -> {
                        actions += path.substringAfter("action=")
                        ok()
                    }
                    path.startsWith("/v1/media?action=") -> {
                        actions += "media:" + path.substringAfter("action=")
                        ok()
                    }
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        dial.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest) = MockResponse().setResponseCode(201)
        }
        val localhost = InetAddress.getByName("127.0.0.1")
        portsOk = runCatching {
            api.start(localhost, 8080)
            dial.start(localhost, 8009)
        }.isSuccess
    }

    @After
    fun stopFakeTv() {
        runCatching { api.shutdown() }
        runCatching { dial.shutdown() }
    }

    private fun ok(body: String = """{"description":"OK"}""") = MockResponse().setBody(body)

    private fun waitForText(text: String, timeout: Long = 15_000, exact: Boolean = false) {
        compose.waitUntil(timeout) {
            compose.onAllNodes(hasText(text, substring = !exact)).fetchSemanticsNodes().isNotEmpty()
        }
    }

    /** Lets a snackbar time out so it isn't in the screenshot or in the way of taps. */
    private fun waitForTextGone(text: String, timeout: Long = 10_000) {
        runCatching {
            compose.waitUntil(timeout) {
                compose.onAllNodes(hasText(text, substring = true)).fetchSemanticsNodes().isEmpty()
            }
        }
    }

    private fun waitForAction(action: String, timeout: Long = 10_000) {
        compose.waitUntil(timeout) { actions.contains(action) }
    }

    private fun shot(name: String) {
        compose.waitForIdle()
        compose.onRoot().captureRoboImage("build/screenshots/$name.png")
    }

    @Test
    fun pairWithPinThenControlTheTv() {
        assumeTrue("ports 8080/8009 must be free for the fake TV", portsOk)

        waitForText("Let's find your TV")
        shot("01-welcome")

        // The "Enter IP address" dialog is skipped here: under Robolectric a text field inside a
        // dialog never goes idle at this screen size (stock Material components, not app code).
        // Start pairing the way its Connect button does.
        val vm = ViewModelProvider(compose.activity)[RemoteViewModel::class.java]
        compose.runOnUiThread { vm.beginManual("127.0.0.1", PairMethod.PIN) }

        waitForText("Enter the code on your TV")
        shot("02-pin")
        compose.onNode(hasSetTextAction()).performTextInput(PIN)

        waitForText("Connected", exact = true) // the status line, not the "Connected to…" message
        waitForTextGone("Connected to")
        shot("03-remote")

        // Centre of the pad is OK; Home is a plain button.
        compose.onNodeWithContentDescription("Direction pad").performClick()
        waitForAction("select")
        compose.onNodeWithContentDescription("Home").performClick()
        waitForAction("home")
        compose.onNodeWithContentDescription("Play/Pause").performClick()
        waitForAction("media:play")

        compose.onNodeWithText("Swipe").performClick()
        waitForText("Swipe to move")
        shot("04-swipe-pad")
        compose.onNodeWithContentDescription("Touchpad. Swipe to move, tap to select.")
            .performTouchInput { swipeRight(durationMillis = 400) }
        waitForAction("dpad_right")

        compose.onNodeWithText("Apps").performClick()
        waitForText("Disney+")
        shot("05-apps")

        compose.onNodeWithContentDescription("Settings").performClick()
        waitForText("Phone volume buttons")
        shot("06-settings")
        compose.onNodeWithText("Dark").performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Remote").performClick()
        compose.onNodeWithText("D-pad").performClick()
        waitForText("Connected", exact = true)
        shot("07-remote-dark")

        assertEquals(TOKEN, (compose.activity.application as FlintApp).store.devices.value.single().token)
    }

    private companion object {
        const val PIN = "4821"
        const val TOKEN = "tokABC1"
        val APPS_JSON = """{"apps":[
            {"packageName":"com.netflix.ninja","name":"Netflix"},
            {"packageName":"com.amazon.firetv.youtube","name":"YouTube"},
            {"packageName":"com.disney.disneyplus","name":"Disney+"},
            {"packageName":"com.hulu.plus","name":"Hulu"},
            {"packageName":"com.plexapp.android","name":"Plex"},
            {"packageName":"com.spotify.tv.android","name":"Spotify"},
            {"packageName":"org.xbmc.kodi","name":"Kodi"},
            {"packageName":"com.apple.atve.amazon.appletv","name":"Apple TV"},
            {"packageName":"tv.pluto.android","name":"Pluto TV"},
            {"packageName":"com.amazon.cloud9","name":"Silk Browser"}
        ]}"""
    }
}
