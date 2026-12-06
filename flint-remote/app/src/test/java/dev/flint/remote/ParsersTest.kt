package dev.flint.remote

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import dev.flint.remote.net.Discovery
import dev.flint.remote.net.KnownApps
import dev.flint.remote.net.RemoteKey
import dev.flint.remote.net.adb.AdbBackend
import dev.flint.remote.net.adb.AdbMessage
import dev.flint.remote.ui.components.zoneFor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.DataInputStream

class ParsersTest {

    @Test
    fun ssdpHeaders() {
        val h = Discovery.parseHeaders(
            "HTTP/1.1 200 OK\r\nLOCATION: http://192.168.1.20:60000/upnp/dev/abc/desc\r\n" +
                "USN: uuid:abc-123::urn:dial-multiscreen-org:service:dial:1\r\nST: urn:dial\r\n\r\n",
        )
        assertEquals("http://192.168.1.20:60000/upnp/dev/abc/desc", h["location"])
        assertEquals("uuid:abc-123::urn:dial-multiscreen-org:service:dial:1", h["usn"])
    }

    @Test
    fun fireTvDescriptionIsRecognised() {
        val xml = """<?xml version="1.0"?><root><device>
            <friendlyName>Living Room&apos;s Fire TV</friendlyName>
            <manufacturer>Amazon</manufacturer><modelName>AFTKA</modelName>
            <UDN>uuid:2b6c0e5a-0000-1111</UDN></device></root>"""
        val tv = Discovery.parseDescription("192.168.1.20", xml, null)!!
        assertEquals("Living Room's Fire TV", tv.name)
        assertEquals("AFTKA", tv.model)
        assertEquals("2b6c0e5a-0000-1111", tv.uuid)
    }

    @Test
    fun otherDevicesAreIgnored() {
        val xml = "<root><device><friendlyName>Speaker</friendlyName><manufacturer>Sonos, Inc.</manufacturer>" +
            "<modelName>One</modelName></device></root>"
        assertNull(Discovery.parseDescription("192.168.1.30", xml, null))
    }

    @Test
    fun appLabels() {
        assertEquals("Netflix", KnownApps.labelFor("com.netflix.ninja"))
        assertEquals("Jellyfin", KnownApps.labelFor("org.jellyfin.androidtv"))
        assertEquals("Pluto TV", KnownApps.labelFor("tv.pluto.android"))
        assertEquals("Streamer", KnownApps.labelFor("com.streamer.app"))
    }

    @Test
    fun packageListParsing() {
        val out = "package:com.netflix.ninja\r\npackage:/data/app/x.apk=org.xbmc.kodi\nnoise\npackage:bad name\n"
        assertEquals(listOf("com.netflix.ninja", "org.xbmc.kodi"), AdbBackend.parsePackages(out))
    }

    @Test
    fun shellQuoting() {
        assertEquals("'plain'", AdbBackend.shellQuote("plain"))
        assertEquals("'it'\\''s'", AdbBackend.shellQuote("it's"))
        assertEquals("'\$(rm -rf /)'", AdbBackend.shellQuote("\$(rm -rf /)"))
    }

    @Test
    fun adbMessageRoundTrip() {
        val m = AdbMessage.open(7, "shell:input keyevent 3")
        val back = AdbMessage.read(DataInputStream(ByteArrayInputStream(m.encode())))
        assertEquals(AdbMessage.OPEN, back.command)
        assertEquals(7, back.arg0)
        assertEquals("shell:input keyevent 3\u0000", back.payloadString)
        assertEquals(24 + 23, m.encode().size)
    }

    @Test
    fun dpadZones() {
        val size = Size(300f, 300f)
        assertEquals(RemoteKey.SELECT, zoneFor(Offset(150f, 150f), size, 0.38f))
        assertEquals(RemoteKey.UP, zoneFor(Offset(150f, 20f), size, 0.38f))
        assertEquals(RemoteKey.DOWN, zoneFor(Offset(150f, 280f), size, 0.38f))
        assertEquals(RemoteKey.LEFT, zoneFor(Offset(20f, 150f), size, 0.38f))
        assertEquals(RemoteKey.RIGHT, zoneFor(Offset(280f, 150f), size, 0.38f))
        assertEquals(RemoteKey.UP, zoneFor(Offset(200f, 40f), size, 0.38f)) // up-right but mostly up
        assertNull(zoneFor(Offset(5f, 5f), size, 0.38f)) // corner, outside the ring
    }
}
