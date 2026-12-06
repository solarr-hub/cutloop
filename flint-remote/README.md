# Flint Remote

An ad-free Android remote for Amazon Fire TV. No ads, no account, no tracking: your phone talks
straight to the TV over your own Wi-Fi.

<p>
  <img src="docs/screenshots/03-remote.png" width="200" alt="Remote with D-pad">
  <img src="docs/screenshots/04-swipe-pad.png" width="200" alt="Swipe pad">
  <img src="docs/screenshots/05-apps.png" width="200" alt="App launcher">
  <img src="docs/screenshots/07-remote-dark.png" width="200" alt="Dark theme">
</p>

<sub>Screenshots come from the end-to-end test, which runs the app against a fake Fire TV.</sub>

## What it does

- **Finds your TV automatically** on the local network (SSDP/DIAL plus a quick subnet check), or
  connect by IP address.
- **Pairs with a 4-digit PIN** shown on the TV. No developer settings needed: it uses the
  remote-control service built into Fire OS, the same one Amazon's own app uses.
- **Big circular D-pad** where the whole ring is the target, not just the arrows, or a **swipe pad**
  (swipe to move, tap for OK, rest your finger to keep scrolling).
- **Press and hold** to repeat: arrows, rewind/fast-forward and volume.
- **Back, Home, Menu, Play/Pause, Rewind, Fast-forward, Power/Sleep/Wake.**
- **Type on your phone** and send the text to the TV's search box.
- **App launcher** with your TV's installed apps; long-press to pin favourites to the remote.
- **Phone volume buttons control the TV** while the remote is open.
- **Optional Developer mode (ADB)**, alone or alongside PIN pairing: volume and mute over HDMI-CEC,
  the full list of installed apps, Backspace/Enter, and a shortcut to open the TV's settings. When both
  are set up, each button uses whichever connection handles it best.
- **Quick Settings tile** for play/pause without opening the app.
- **Several TVs**, follows a TV when its IP address changes, haptics, dark/light/system theme and
  Material You colours.

## Install

Download `app-release.apk` from the latest **Flint Remote (Android APK)** run under the repository's
**Actions** tab (artifact `flint-remote-apk`), copy it to your phone and open it. Android will ask you
to allow installs from that source the first time. If an update won't install over an older copy,
uninstall the old one first (see the signing note under [Building](#building)).

Requires Android 8.0 or newer. Your phone and Fire TV must be on the same Wi-Fi network (not a
guest network that isolates devices).

## Pair with your TV

1. Turn the TV on and open Flint Remote.
2. Tap your Fire TV in the list (or **Enter IP address**: on the TV it's under *Settings → My Fire
   TV → About → Network*).
3. Type the 4-digit code that appears on the TV. Done.

### Developer mode (optional)

Gives you volume, mute, power and every installed app.

1. On the TV: *Settings → My Fire TV → About*, then click the device name 7 times until it says
   you're a developer.
2. *My Fire TV → Developer options → ADB debugging*: **On**.
3. In Flint: on the TV's card choose **⋮ → Add Developer mode**, then **Connect**.
4. On the TV, tick **Always allow from this computer** and choose **OK**.

## Troubleshooting

| Problem | Try |
| --- | --- |
| TV isn't found | Same Wi-Fi as the phone? Some routers block device discovery: use **Enter IP address**. |
| "Can't reach the TV" | The TV may be fully off or asleep on a deep power-saving setting. Wake it with its own remote once, then **Retry**. |
| No PIN appears | Tap **Show a new one**. If it still fails, use Developer mode. |
| Volume does nothing | Volume needs Developer mode, and HDMI-CEC turned on for your TV/soundbar (*Settings → Display & Sounds → HDMI CEC Device Control*). |
| "Needs pairing" | The TV forgot this phone (reset or update). Tap **Pair again**. |

## Privacy

Flint only talks to devices on your local network. There are no ads, analytics, crash reporters,
accounts or cloud services. Pairing tokens and the ADB key stay in the app's private storage on
your phone and are excluded from backups.

## How it works

- **Built-in remote service** (PIN pairing): a DIAL request on port 8009 wakes the service; the
  API is HTTPS on port 8080 with the TV's self-signed certificate. Amazon doesn't document this
  API, so Flint is defensive: it wakes and retries, and learns which request formats a given
  firmware accepts (for example the fast-forward body and the text-input route).
- **ADB over Wi-Fi** (Developer mode): a small ADB client written in Kotlin, port 5555 with RSA
  authentication. Its key format and signatures are tested byte-for-byte against Google's
  official `adb` tool.

### Known limits

- Fire TV models running Vega OS (not Fire OS) may not offer either connection.
- Volume over the PIN connection depends on firmware; Developer mode is the reliable route.
- Typing over Developer mode can't send every character (an Android `input text` limit). The PIN
  connection handles any text.

## Building

```sh
cd flint-remote
./gradlew testDebugUnitTest   # unit + end-to-end tests (Robolectric, fake Fire TV)
./gradlew assembleRelease     # app/build/outputs/apk/release/app-release.apk
```

Needs JDK 17+ and the Android SDK (`ANDROID_HOME`, platform 36). The end-to-end test runs the real
app against a fake Fire TV on `127.0.0.1:8080`/`8009` and writes screenshots to
`app/build/screenshots/`.

Release builds use the local debug key unless you set `FLINT_KEYSTORE_PATH`,
`FLINT_KEYSTORE_PASSWORD`, `FLINT_KEY_ALIAS` and `FLINT_KEY_PASSWORD`. Builds signed with different
keys can't update each other, so uninstall first if you switch.

The GitHub Actions build is signed with that runner's throwaway debug key, so each run's APK has a
different signature and won't install over the previous one. To get updatable builds, add a keystore
as repository secrets: `FLINT_KEYSTORE_BASE64` (the `.jks` file, base64-encoded),
`FLINT_KEYSTORE_PASSWORD`, `FLINT_KEY_ALIAS` and `FLINT_KEY_PASSWORD`.

---

Not affiliated with or endorsed by Amazon. Fire TV is a trademark of Amazon.com, Inc. or its
affiliates.
