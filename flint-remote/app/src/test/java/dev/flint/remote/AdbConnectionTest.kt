package dev.flint.remote

import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.TvException
import dev.flint.remote.net.adb.AdbBackend
import dev.flint.remote.net.adb.AdbConnection
import dev.flint.remote.net.adb.AdbKey
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class AdbConnectionTest {
    private val key = AdbKey.generate()
    private val adbd = FakeAdbd()

    @After
    fun tearDown() = adbd.close()

    @Test
    fun firstConnectionAsksForApprovalThenRunsCommands() = runBlocking {
        var asked = false
        val conn = AdbConnection("127.0.0.1", adbd.port, key)
        conn.connect(onApprovalNeeded = { asked = true })
        assertTrue("TV should prompt for a new key", asked)
        assertTrue(conn.banner.contains("ro.product.model=AFTTEST"))
        assertEquals("hi\n", conn.exec("echo hi"))
        conn.close()
    }

    @Test
    fun knownKeyConnectsWithoutPrompt() = runBlocking {
        AdbConnection("127.0.0.1", adbd.port, key).apply { connect() }.close()
        var asked = false
        val again = AdbConnection("127.0.0.1", adbd.port, key)
        again.connect(onApprovalNeeded = { asked = true })
        assertEquals(1, adbd.prompts)
        assertTrue(!asked)
        again.close()
    }

    @Test
    fun silentReconnectWithUnknownKeyFailsAsNotPaired() {
        val conn = AdbConnection("127.0.0.1", adbd.port, key)
        try {
            conn.connect(allowNewKey = false)
            fail("expected NOT_PAIRED")
        } catch (e: TvException) {
            assertEquals(FailureKind.NOT_PAIRED, e.kind)
        }
    }

    @Test
    fun declinedPromptIsReported() {
        FakeAdbd(approveNewKeys = false).use { declining ->
            try {
                AdbConnection("127.0.0.1", declining.port, key).connect()
                fail("expected failure")
            } catch (e: TvException) {
                assertEquals(FailureKind.NOT_PAIRED, e.kind)
            }
        }
    }

    @Test
    fun closedPortIsUnreachableWithHelpfulMessage() {
        val port = java.net.ServerSocket(0).use { it.localPort }
        try {
            AdbConnection("127.0.0.1", port, key).connect()
            fail("expected failure")
        } catch (e: TvException) {
            assertEquals(FailureKind.UNREACHABLE, e.kind)
            assertTrue(e.message!!.contains("ADB debugging"))
        }
    }

    @Test
    fun backendSendsKeysTextAndLaunchesThroughShell() = runBlocking {
        adbd.execResponder = { cmd ->
            when {
                cmd == "pm list packages" -> "package:com.netflix.ninja\npackage:com.amazon.tv.launcher\npackage:org.example.cool\n"
                cmd == "pm list packages -3" -> "package:com.netflix.ninja\npackage:org.example.cool\n"
                cmd.contains("resolve-activity") -> "Starting: Intent { cmp=com.netflix.ninja/.MainActivity }\n"
                else -> ""
            }
        }
        val backend = AdbBackend("127.0.0.1", key, adbd.port)
        backend.connect()
        assertEquals("AFTTEST", backend.model)
        backend.pressKey(22)
        backend.pressKey(23)
        backend.sendText("it's here")
        val apps = backend.apps()
        backend.launchApp("com.netflix.ninja")

        repeat(50) { if (adbd.shellInput.size < 3) delay(20) }
        val typed = adbd.shellInput.joinToString("")
        assertTrue(typed, typed.contains("input keyevent 22\n"))
        assertTrue(typed, typed.contains("input keyevent 23\n"))
        assertTrue(typed, typed.contains("input text 'it'\\''s%shere'\n"))
        assertEquals(listOf("Example" to "org.example.cool", "Netflix" to "com.netflix.ninja"),
            apps.map { it.name to it.packageName })
        assertTrue(adbd.execCommands.any { it.contains("LEANBACK_LAUNCHER com.netflix.ninja") })
        backend.dispose()
    }

    @Test
    fun backendReconnectsAfterDrop() = runBlocking {
        val backend = AdbBackend("127.0.0.1", key, adbd.port)
        backend.connect()
        backend.pressKey(19)
        backend.close() // simulate the socket dropping
        backend.pressKey(20) // should silently reconnect (key already approved)
        repeat(50) { if (adbd.shellInput.size < 2) delay(20) }
        assertTrue(adbd.shellInput.joinToString("").contains("input keyevent 20"))
        assertEquals(1, adbd.prompts)
        backend.dispose()
    }
}
