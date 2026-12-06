package dev.flint.remote.net

/**
 * Every button the remote can press.
 *
 * [lightningAction] is the `action=` value for the Fire TV's built-in remote service
 * (`POST /v1/FireTV?action=...`), or null when that service handles the key some other
 * way (media keys) or not at all. [keyCode] is the Android KeyEvent code used over ADB.
 */
enum class RemoteKey(val lightningAction: String?, val keyCode: Int) {
    UP("dpad_up", 19),
    DOWN("dpad_down", 20),
    LEFT("dpad_left", 21),
    RIGHT("dpad_right", 22),
    SELECT("select", 23),
    BACK("back", 4),
    HOME("home", 3),
    MENU("menu", 82),

    PLAY_PAUSE(null, 85),
    REWIND(null, 89),
    FAST_FORWARD(null, 90),

    VOLUME_UP("volume_up", 24),
    VOLUME_DOWN("volume_down", 25),
    MUTE("volume_mute", 164),

    /** Toggles the TV over HDMI-CEC (built-in service) or the Fire TV's power key (ADB). */
    POWER("power", 26),
    SLEEP("sleep", 223),
    WAKE(null, 224),

    // ADB-only extras
    SETTINGS(null, 176),
    SEARCH(null, 84),
    DELETE(null, 67),
    ENTER(null, 66),
    ;

    val isNavigation: Boolean
        get() = this == UP || this == DOWN || this == LEFT || this == RIGHT

    val isVolume: Boolean
        get() = this == VOLUME_UP || this == VOLUME_DOWN || this == MUTE
}

/** An app installed on (or known to run on) the TV. */
data class TvApp(
    val packageName: String,
    val name: String,
    val iconUrl: String? = null,
)

/** Why a command failed, so the UI can say something useful. */
enum class FailureKind {
    /** TV didn't answer: asleep, off, wrong IP or different Wi-Fi. */
    UNREACHABLE,

    /** Pairing token rejected or ADB key not authorised. */
    NOT_PAIRED,

    /** The connection type in use can't do this. */
    UNSUPPORTED,

    /** Anything else (TV said no). */
    FAILED,
}

class TvException(
    val kind: FailureKind,
    message: String,
    cause: Throwable? = null,
) : Exception(message, cause)
