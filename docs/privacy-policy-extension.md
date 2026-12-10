# Haul browser extension: privacy policy

Last updated: 10 December 2026

The Haul extension connects your browser to the Haul download manager app on your own
computer. This policy explains what the extension reads and where it goes.

## The short version

- The extension sends data **only to the Haul app on your computer**, at `http://127.0.0.1:47321`.
  It never sends anything to us or to any other server.
- We do not collect, store, sell or share any of your data.
- There are no ads, no analytics and no tracking.

## What the extension reads, and why

| Data | When | Why |
| --- | --- | --- |
| The address, file name, size and page title of a download | When you send a link, video or file to Haul, or when Haul catches a browser download (you can turn this off) | So Haul can download the file |
| Cookies for the download's website | Only when a download is sent to Haul | Many sites only serve files to signed-in visitors. Haul uses the cookies once, for that download |
| Request headers and form data of the request that started a download | Kept in memory for up to 2 minutes, then dropped | Some downloads start from a form or need specific headers; Haul repeats the request exactly |
| Video stream addresses on the page you are viewing | While a page plays media | To offer "Download this video" with a list of qualities |
| Links on the page you are viewing | Only when you open the extension's popup | To list the files on the page you can download |
| Your settings and pairing code | Stored in your browser | So the extension remembers your choices and can talk to Haul |

All of this goes only to the Haul app running on the same computer, and only after you pair
the extension with Haul using the code the app shows you. Haul stores your downloads on your
computer. Nothing is sent over the internet by the extension itself, except fetching a video's
quality list from the site you are watching.

## Your choices

- Turn off catching browser downloads, or turn it off for one site, in the extension popup.
- Hide the video button in the extension popup.
- Unpair or remove the extension at any time; its stored settings are deleted with it.

## Contact

Questions about this policy: open an issue at https://github.com/Kawshik-khan/Haul/issues
