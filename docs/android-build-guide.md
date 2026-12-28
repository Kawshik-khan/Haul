# Building Haul for Android (APK)

Haul's core engine (multi-connection HTTP, YouTube InnerTube fast-path, HLS `.m3u8`, DASH `.mpd`, pure-Rust MP4/TS muxer, SQLite, and Torrents) is 100% pure Rust with **no `yt-dlp` and no `ffmpeg` binaries needed** on Android.

Run these steps on your PC that already has **Android SDK + NDK + Java (JDK 17+)** installed.

---

## 1. Prerequisites (one-time on your SDK/NDK PC)

Verify environment variables are set:
```powershell
$env:ANDROID_HOME   # e.g. C:\Users\<you>\AppData\Local\Android\Sdk
$env:NDK_HOME       # e.g. $env:ANDROID_HOME\ndk\<version>
$env:JAVA_HOME      # e.g. C:\Program Files\Android\Android Studio\jbr
```

Install the Rust Android target(s):
```powershell
rustup target add aarch64-linux-android
# Optional (for older 32-bit phones or x86_64 emulators):
# rustup target add armv7-linux-androideabi x86_64-linux-android
```

---

## 2. Initialize & Patch the Android Project

From the `haul-app` folder:
```powershell
cd haul-app
npm install
npm run android:init
npm run android:prepare
```

What `npm run android:prepare` (`scripts/prepare-android.ps1`) does automatically:
- Installs `MainActivity.kt` with **Share → Haul** (`ACTION_SEND`) and **`magnet:`** (`ACTION_VIEW`) intent handling, forwarding shared links directly into Haul's quality picker.
- Patches `AndroidManifest.xml` with required permissions (`INTERNET`, `WAKE_LOCK`, `POST_NOTIFICATIONS`, media/storage permissions), `usesCleartextTraffic="true"`, and `singleTask` launch mode.

---

## 3. Build the Production APK

Build an ARM64 APK (modern Android phones):
```powershell
npx tauri android build --apk --target aarch64
```

Or build a universal APK (all ABIs):
```powershell
npm run android:build
```

The generated APK will be under:
```
haul-app\src-tauri\gen\android\app\build\outputs\apk\universal\release\
```
(or `arm64\release\` when using `--target aarch64`).

### Unsigned vs Signed APK
- `tauri android build` produces an **unsigned** release APK unless you configure a keystore in `src-tauri/gen/android/app/build.gradle.kts` / `keystore.properties`.
- For quick testing on your own phone over USB (with USB Debugging enabled):
  ```powershell
  npm run android:dev
  ```
- To sign the release APK for distribution on your website / GitHub Releases:
  1. Generate a keystore once:
     ```powershell
     keytool -genkey -v -keystore haul-release.jks -keyalg RSA -keysize 2048 -validity 10000 -alias haul
     ```
  2. Sign with Android SDK's `apksigner`:
     ```powershell
     & "$env:ANDROID_HOME\build-tools\<version>\apksigner.bat" sign --ks haul-release.jks --ks-key-alias haul --out Haul-android-arm64.apk <unsigned.apk>
     ```

---

## 4. How to Download Videos on Android
1. **From YouTube / Chrome / any app:** tap **Share → Haul** — Haul opens the quality picker (4K, 1080p, 720p, Sound only…) immediately.
2. **Direct paste:** open Haul and paste any YouTube link, `.m3u8` / `.mpd` stream, HTTP file link, or `magnet:` link.
3. **Where files are saved:** `/storage/emulated/0/Download/Haul/<Category>/` (falls back to Haul's app storage if external storage is restricted).
