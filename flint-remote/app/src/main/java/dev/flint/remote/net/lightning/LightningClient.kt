package dev.flint.remote.net.lightning

import dev.flint.remote.net.FailureKind
import dev.flint.remote.net.TvApp
import dev.flint.remote.net.TvException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import okhttp3.ConnectionSpec
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import org.json.JSONTokener
import java.io.IOException
import java.security.SecureRandom
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager

/**
 * Client for the remote-control service built into Fire OS (the one Amazon's own phone app
 * uses). It needs no developer settings: you ask the TV to show a 4-digit PIN, send the PIN
 * back, and get a client token that authorises later commands.
 *
 *  - Wake/start the service: `POST http://<tv>:8009/apps/FireTVRemote` (DIAL)
 *  - API: `https://<tv>:8080/v1/...` with a self-signed certificate
 *  - Headers: `x-api-key` (a fixed public value) and `x-client-token` (from pairing)
 *
 * The API is not publicly documented, so this client is deliberately forgiving: it wakes and
 * retries when the service is asleep and learns which request shapes a given TV accepts.
 */
class LightningClient(
    val host: String,
    @Volatile var token: String? = null,
    private val http: OkHttpClient = Http.secure,
    private val plain: OkHttpClient = Http.plain,
    private val apiPort: Int = API_PORT,
    private val dialPort: Int = DIAL_PORT,
    private val scheme: String = "https",
) {
    /** Remembered per TV: the text route and media-scan body shapes that worked last time. */
    private var textRoute = TEXT_ROUTES.first()
    private val scanVariant = IntArray(2)

    /** Starts the remote service if the TV is idle. Never throws. */
    suspend fun wake(): Boolean = withContext(Dispatchers.IO) {
        val request = Request.Builder()
            .url("http://$host:$dialPort/apps/FireTVRemote")
            .post(ByteArray(0).toRequestBody("text/plain".toMediaType()))
            .header("Connection", "close")
            .build()
        val ok = try {
            plain.newCall(request).execute().use { it.code < 400 }
        } catch (e: IOException) {
            false
        }
        if (ok) delay(300) // give the service a moment to start listening, as the stock app does
        ok
    }

    /** Asks the TV to show a pairing PIN on screen. */
    suspend fun showPin(friendlyName: String) {
        wake()
        val body = JSONObject().put("friendlyName", friendlyName).toString()
        val res = call("POST", "/v1/FireTV/pin/display", body, auth = false, readTimeoutMs = 8_000)
        if (!res.isSuccess) {
            throw TvException(FailureKind.FAILED, "The TV refused to show a PIN (HTTP ${res.code}).")
        }
    }

    /** Sends the PIN the user typed. Returns the client token, or null if the PIN was wrong. */
    suspend fun verifyPin(pin: String): String? {
        val body = JSONObject().put("pin", pin).toString()
        val res = call("POST", "/v1/FireTV/pin/verify", body, auth = false, readTimeoutMs = 8_000)
        if (!res.isSuccess) return null
        val token = parseToken(res.body)
        if (token != null) this.token = token
        return token
    }

    /** Lightweight authenticated call; doubles as a token check. */
    suspend fun status(): JSONObject? {
        val res = call("GET", "/v1/FireTV/status")
        res.throwIfAuthFailed()
        return if (res.isSuccess) runCatching { JSONObject(res.body) }.getOrNull() else null
    }

    /** Presses a remote button, e.g. `dpad_up`, `select`, `home`, `power`. */
    suspend fun key(action: String) {
        val res = call("POST", "/v1/FireTV?action=$action")
        res.requireOk("Button \"$action\"")
    }

    /** Play/pause toggle (the service has no separate pause). */
    suspend fun playPause() {
        call("POST", "/v1/media?action=play").requireOk("Play/Pause")
    }

    /**
     * Fast-forward / rewind. Firmware versions disagree on the body, so try each known
     * shape until one is accepted and remember it.
     */
    suspend fun scan(forward: Boolean) {
        val variants = if (forward) SCAN_FORWARD else SCAN_BACK
        val slot = if (forward) 0 else 1
        val start = scanVariant[slot]
        var last: Response? = null
        for (i in variants.indices) {
            val idx = (start + i) % variants.size
            val res = call("POST", "/v1/media?action=scan", variants[idx])
            res.throwIfAuthFailed()
            if (res.isSuccess && !res.isBadArguments) {
                scanVariant[slot] = idx
                return
            }
            last = res
        }
        throw TvException(
            FailureKind.UNSUPPORTED,
            "This Fire TV didn't accept ${if (forward) "fast-forward" else "rewind"} (HTTP ${last?.code}).",
        )
    }

    /**
     * Types text into the focused field. Current firmware uses `/keyboard`; some older builds
     * only accept `/text`. Use whichever worked last and fall back on an error status.
     */
    suspend fun sendText(text: String) {
        val body = JSONObject().put("text", text).toString()
        val first = textRoute
        val res = call("POST", first, body)
        res.throwIfAuthFailed()
        if (res.isSuccess && !res.isBadArguments) return
        val other = TEXT_ROUTES.first { it != first }
        val retry = call("POST", other, body)
        retry.throwIfAuthFailed()
        if (retry.isSuccess && !retry.isBadArguments) {
            textRoute = other
            return
        }
        throw TvException(FailureKind.FAILED, "The TV didn't accept the text. Is a text box selected?")
    }

    suspend fun launchApp(packageName: String) {
        call("POST", "/v1/FireTV/app/$packageName").requireOk("Opening the app")
    }

    /** Installed apps with display names (and icons when the TV provides them). */
    suspend fun apps(): List<TvApp> {
        val res = call("GET", "/v1/FireTV/appsV2", readTimeoutMs = 8_000)
        res.requireOk("Loading apps")
        return parseApps(res.body)
    }

    // ---------------------------------------------------------------------------------------

    private class Response(val code: Int, val body: String) {
        val isSuccess get() = code in 200..299
        val isAuthFailure get() = code == 401 || code == 403
        val isBadArguments get() = body.contains("Bad arguments", ignoreCase = true)

        fun throwIfAuthFailed() {
            if (isAuthFailure) {
                throw TvException(FailureKind.NOT_PAIRED, "The TV no longer recognises this phone. Pair again.")
            }
        }

        fun requireOk(what: String) {
            throwIfAuthFailed()
            if (isSuccess && !isBadArguments) return
            val kind = if (code == 400 || code == 404 || code == 405 || isBadArguments) {
                FailureKind.UNSUPPORTED
            } else {
                FailureKind.FAILED
            }
            throw TvException(kind, "$what failed (HTTP $code).")
        }
    }

    /**
     * Performs a request. If the TV can't be reached, wake the service over DIAL and retry
     * once: the API port only listens while the service is running.
     */
    private suspend fun call(
        method: String,
        path: String,
        jsonBody: String? = null,
        auth: Boolean = true,
        readTimeoutMs: Long = 4_000,
    ): Response = withContext(Dispatchers.IO) {
        try {
            execute(method, path, jsonBody, auth, readTimeoutMs)
        } catch (first: IOException) {
            wake()
            try {
                execute(method, path, jsonBody, auth, readTimeoutMs)
            } catch (second: IOException) {
                throw TvException(
                    FailureKind.UNREACHABLE,
                    "Can't reach the TV at $host. Is it on and on the same Wi-Fi?",
                    second,
                )
            }
        }
    }

    private fun execute(
        method: String,
        path: String,
        jsonBody: String?,
        auth: Boolean,
        readTimeoutMs: Long,
    ): Response {
        val body: RequestBody? = when {
            jsonBody != null -> jsonBody.toRequestBody(JSON)
            method == "POST" -> ByteArray(0).toRequestBody(null)
            else -> null
        }
        val builder = Request.Builder()
            .url("$scheme://$host:$apiPort$path")
            .method(method, body)
            .header("x-api-key", API_KEY)
            .header("User-Agent", USER_AGENT)
            .header("Accept-Encoding", "identity")
        if (auth) token?.let { builder.header("x-client-token", it) }
        val client = if (readTimeoutMs == 4_000L) http else {
            http.newBuilder().readTimeout(readTimeoutMs, TimeUnit.MILLISECONDS).build()
        }
        client.newCall(builder.build()).execute().use { res ->
            return Response(res.code, res.body?.string().orEmpty())
        }
    }

    companion object {
        const val API_KEY = "0987654321"
        const val API_PORT = 8080
        const val DIAL_PORT = 8009
        private const val USER_AGENT = "okhttp/4.10.0"
        private val JSON = "application/json; charset=utf-8".toMediaType()
        private val TEXT_ROUTES = listOf("/v1/FireTV/keyboard", "/v1/FireTV/text")

        private val SCAN_FORWARD = listOf(
            """{"direction":"forward","keyAction":{"keyActionType":"keyDown"}}""",
            """{"direction":"forward","durationInSeconds":"10","speed":"1"}""",
        )
        private val SCAN_BACK = listOf(
            """{"direction":"back","keyAction":{"keyActionType":"keyDown"}}""",
            """{"direction":"backward","durationInSeconds":"10","speed":"1"}""",
            """{"direction":"backward","keyAction":{"keyActionType":"keyDown"}}""",
        )

        /** `{"description":"<token>"}` on success; empty or missing description means a wrong PIN. */
        fun parseToken(body: String): String? {
            val json = runCatching { JSONObject(body) }.getOrNull() ?: return null
            val token = json.optString("description").ifBlank { json.optString("clientToken") }.trim()
            if (token.isEmpty() || token.contains("invalid", ignoreCase = true) ||
                token.contains(" ")
            ) {
                return null
            }
            return token
        }

        private val PACKAGE_KEYS = listOf("packageName", "package", "appId", "applicationId", "pkg", "id")
        private val NAME_KEYS = listOf("name", "displayName", "appName", "title", "label")
        private val ICON_KEYS = listOf(
            "iconArtSmallUri", "iconUrl", "iconUri", "icon", "iconArtLargeUri", "imageUrl", "image",
        )

        /**
         * The app list's exact schema isn't documented, so parse it loosely: find the first
         * array of objects anywhere in the response and pick out package/name/icon fields.
         */
        fun parseApps(body: String): List<TvApp> {
            val root = runCatching { JSONTokener(body).nextValue() }.getOrNull() ?: return emptyList()
            val array = findObjectArray(root, depth = 0) ?: return emptyList()
            val out = LinkedHashMap<String, TvApp>()
            for (i in 0 until array.length()) {
                val obj = array.optJSONObject(i) ?: continue
                val pkg = firstString(obj, PACKAGE_KEYS)?.takeIf { looksLikePackage(it) } ?: continue
                val name = firstString(obj, NAME_KEYS)?.takeIf { it.isNotBlank() } ?: pkg
                val icon = firstString(obj, ICON_KEYS)?.takeIf { it.startsWith("http") }
                out.putIfAbsent(pkg, TvApp(pkg, name, icon))
            }
            return out.values.toList()
        }

        private fun findObjectArray(node: Any?, depth: Int): JSONArray? {
            if (depth > 4) return null
            when (node) {
                is JSONArray -> {
                    if (node.length() > 0 && node.opt(0) is JSONObject) return node
                }
                is JSONObject -> {
                    val keys = node.keys().asSequence().toList()
                    // Prefer obviously-named collections first.
                    val ordered = keys.sortedBy { k ->
                        if (k.contains("app", ignoreCase = true) || k == "items" || k == "data") 0 else 1
                    }
                    for (k in ordered) {
                        findObjectArray(node.opt(k), depth + 1)?.let { return it }
                    }
                }
            }
            return null
        }

        private fun firstString(obj: JSONObject, keys: List<String>): String? {
            for (k in keys) {
                val v = obj.opt(k)
                if (v is String && v.isNotBlank()) return v
            }
            return null
        }

        private fun looksLikePackage(s: String) =
            s.contains('.') && s.none { it.isWhitespace() || it == '/' }
    }
}

/** Shared HTTP clients. The trusting one is used only for the TV's self-signed local API. */
object Http {
    private val trustAll = object : X509TrustManager {
        override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) = Unit
        override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) = Unit
        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }

    val plain: OkHttpClient by lazy {
        OkHttpClient.Builder()
            .connectTimeout(2_000, TimeUnit.MILLISECONDS)
            .readTimeout(3_000, TimeUnit.MILLISECONDS)
            .retryOnConnectionFailure(false)
            .build()
    }

    val secure: OkHttpClient by lazy {
        val ssl = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trustAll), SecureRandom()) }
        OkHttpClient.Builder()
            .sslSocketFactory(ssl.socketFactory, trustAll)
            .hostnameVerifier { _, _ -> true }
            .connectionSpecs(listOf(ConnectionSpec.MODERN_TLS, ConnectionSpec.COMPATIBLE_TLS))
            .connectTimeout(3_000, TimeUnit.MILLISECONDS)
            .readTimeout(4_000, TimeUnit.MILLISECONDS)
            .retryOnConnectionFailure(true)
            .build()
    }
}
