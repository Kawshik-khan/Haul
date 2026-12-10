# Chrome Web Store submission: Haul extension

Everything to paste into the Chrome Web Store Developer Dashboard
(https://chrome.google.com/webstore/devconsole). One-time developer fee: US$5.

## 1. Package

Build: `python store/chrome/pack.py` (from `haul-app/`), then upload
`haul-app/haul-extension-<version>-store.zip`.
Raise `version` in `extension/manifest.json` before every new upload; the store refuses a
version it has already seen.

## 2. Store listing tab

**Name:** Haul

**Summary** (max 132 characters):

> Send links, videos and browser downloads to the Haul download manager for faster, resumable downloads.

**Category:** Productivity (Tools)

**Language:** English

**Description:**

> Haul is a fast download manager for Windows. This extension connects your browser to the
> Haul app, so your downloads go through Haul instead of the browser.
>
> What it does
> • Catches browser downloads and hands them to Haul. Haul splits each file into parts and
>   downloads them at the same time, so big files finish faster.
> • Pause and resume. If your connection drops, Haul carries on where it stopped.
> • Adds "Download this video" to videos on supported sites. Pick a quality and Haul saves it.
> • Right-click any link, image, video or audio file and choose "Download link with Haul".
> • The popup lists the files on the page you are viewing, so you can grab them in one click.
> • Shows what Haul is downloading right now, with pause and resume buttons.
> • Choose which file types Haul catches, or turn catching off for a site.
>
> Requires the Haul app for Windows. Pair the extension once with the code Haul shows you.
>
> Private by design: the extension talks only to the Haul app on your own computer. No
> accounts, no ads, no tracking.

**Icon:** `extension/icons/128.png` (already 128×128).

**Screenshots** (at least 1, up to 5; 1280×800 or 640×400, PNG or JPEG): see section 6.

**Small promo tile** (440×280): optional, but listings without one rank lower in search.

## 3. Privacy tab

**Single purpose:**

> Hand downloads from the browser to the Haul download manager app installed on the same computer.

**Permission justifications:**

| Permission | Justification to paste |
| --- | --- |
| `downloads` | Catches downloads the browser starts so they can be handed to the Haul app, and resumes them in the browser if Haul is not running. |
| `contextMenus` | Adds "Download link with Haul" and "Download this with Haul" to the right-click menu. |
| `storage` | Saves the user's settings and the pairing code that lets the extension talk to the Haul app. |
| `cookies` | Many sites only serve files to signed-in users. When a download is sent to Haul, the cookies for that download's site are passed to the Haul app on the same computer so the download works. They are not sent anywhere else. |
| `activeTab` | Reads the current tab's address and title when the user opens the popup, so downloads are labelled and sent with the right referrer. |
| `scripting` | When the user opens the popup, lists the downloadable links and the video on the current page. |
| `webRequest` | Detects video streams (HLS, DASH, media files) while a page plays them, to offer "Download this video", and remembers the headers and form data of the request that started a download for up to 2 minutes, so Haul can repeat that request exactly. |
| Host permission `<all_urls>` | Downloads and videos can come from any website. Needed to read download cookies and request details, and to show the video button, on whichever site the user downloads from. |
| Remote code | **No**, I am not using remote code. (All scripts are in the package.) |

**Data usage** (tick these):

- [x] Authentication information (site cookies, used only to complete a download)
- [x] Web history (addresses of pages and files the user downloads from)
- [x] Website content (links and video details on the current page)

Then tick all three certifications:

- [x] I do not sell or transfer user data to third parties, outside of the approved use cases
- [x] I do not use or transfer user data for purposes that are unrelated to my item's single purpose
- [x] I do not use or transfer user data to determine creditworthiness or for lending purposes

**Privacy policy URL:**

> https://github.com/Kawshik-khan/Haul/blob/main/docs/privacy-policy-extension.md

(Works once that file is pushed to GitHub and the repository is public.)

## 4. Distribution tab

- Visibility: **Public** (or **Unlisted** to test with a link first).
- Regions: all.

## 5. Reviewer notes (Test instructions tab)

> This extension needs the Haul Windows app, which runs a local server at 127.0.0.1:47321.
> Without it, the popup shows "Haul is not running" and browser downloads continue normally
> in the browser (nothing is lost). Download the app here: <link to your Haul installer>.
> To test: install Haul, open it, copy the pairing code from Settings, paste it into the
> extension popup, then click any download link.

Expect an in-depth review (a few days to a few weeks) because of `cookies`, `webRequest` and
`<all_urls>`.

## 6. Screenshots to take

Size the browser window so the shot is 1280×800, with Haul running and paired:

1. A video page with the "Download this video" button and its quality menu open.
2. The popup on a page with several files listed.
3. The popup's "Downloading now" card with a download in progress.
4. The right-click menu showing "Download link with Haul".
5. The Haul app with downloads running (shows what the extension feeds into).

## Why YouTube is off in the store build

The Chrome Web Store rejects extensions that download YouTube videos. `pack.py` blocks
YouTube in the store zip only: no video button there, no video card in the popup, and Haul
refuses YouTube links sent from the extension. The unpacked `extension/` folder is unchanged
and still works on YouTube.
