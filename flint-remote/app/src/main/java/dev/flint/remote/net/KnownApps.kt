package dev.flint.remote.net

/** Friendly names for common Fire TV apps, plus a fallback quick-launch list. */
object KnownApps {
    val names: Map<String, String> = mapOf(
        "com.netflix.ninja" to "Netflix",
        "com.amazon.firetv.youtube" to "YouTube",
        "com.google.android.youtube.tv" to "YouTube",
        "com.google.android.youtube.tvunplugged" to "YouTube TV",
        "com.amazon.avod" to "Prime Video",
        "com.amazon.avod.thirdpartyclient" to "Prime Video",
        "com.disney.disneyplus" to "Disney+",
        "com.hulu.plus" to "Hulu",
        "com.wbd.stream" to "Max",
        "com.hbo.hbonow" to "Max",
        "com.apple.atve.amazon.appletv" to "Apple TV",
        "com.peacocktv.peacockandroid" to "Peacock",
        "com.cbs.ott" to "Paramount+",
        "com.sling" to "Sling TV",
        "com.plexapp.android" to "Plex",
        "org.jellyfin.androidtv" to "Jellyfin",
        "com.emby.embyatv" to "Emby",
        "org.xbmc.kodi" to "Kodi",
        "org.videolan.vlc" to "VLC",
        "com.spotify.tv.android" to "Spotify",
        "com.amazon.bueller.music" to "Amazon Music",
        "com.pandora.android.gtv" to "Pandora",
        "tv.twitch.android.app" to "Twitch",
        "tv.twitch.android.viewer" to "Twitch",
        "com.crunchyroll.crunchyroid" to "Crunchyroll",
        "com.tubitv" to "Tubi",
        "tv.pluto.android" to "Pluto TV",
        "com.amazon.cloud9" to "Silk Browser",
        "com.amazon.venezia" to "Appstore",
        "uk.co.bbc.iplayer" to "BBC iPlayer",
        "com.bskyb.nowtv.beta" to "NOW",
        "air.ITVMobilePlayer" to "ITVX",
        "com.channel4.ondemand" to "Channel 4",
        "com.stremio.one" to "Stremio",
    )

    /** Shown when the TV can't tell us what's installed. */
    val fallback: List<TvApp> = listOf(
        "com.netflix.ninja",
        "com.amazon.firetv.youtube",
        "com.disney.disneyplus",
        "com.hulu.plus",
        "com.apple.atve.amazon.appletv",
        "com.plexapp.android",
        "com.spotify.tv.android",
        "org.xbmc.kodi",
        "com.amazon.cloud9",
    ).map { TvApp(it, names.getValue(it)) }

    private val generic = setOf(
        "com", "org", "net", "tv", "io", "air", "uk", "co", "android", "app", "apps", "amazon",
        "firetv", "fire", "mobile", "player", "client", "atv", "androidtv", "gtv", "ott", "plus",
        "beta", "release", "prod",
    )

    /** "com.example.streamer" -> "Example". Good enough when the TV gives no label. */
    fun labelFor(packageName: String): String {
        names[packageName]?.let { return it }
        val part = packageName.split('.')
            .firstOrNull { it.lowercase() !in generic && it.length > 1 }
            ?: packageName.substringAfterLast('.')
        return part.replaceFirstChar { it.uppercase() }
    }
}
