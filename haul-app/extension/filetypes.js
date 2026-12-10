// File types Haul catches from the browser. Shared by background.js (importScripts) and popup.js.
// Space separated; * matches anything, so r0* catches .r00, .r01 and so on.
const DEFAULT_FILE_TYPES = [
  '7z zip rar r0* r1* tar gz tgz bz2 xz zst cab iso img dmg',
  'exe msi msix msu appx apk xapk deb rpm',
  'mp4 mkv avi mov wmv flv webm m4v mpg mpeg 3gp ts',
  'mp3 m4a aac flac wav ogg opus wma',
  'pdf epub djvu',
  'bin torrent',
].join(' ');

// "zip  .RAR r0*" -> a test for a file name's extension
function fileTypeTest(list) {
  const words = String(list || '').toLowerCase().split(/[\s,;]+/).map((w) => w.replace(/^\*?\./, '')).filter(Boolean);
  if (!words.length) return () => true; // an empty list catches everything
  const esc = (w) => w.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
  const re = new RegExp(`^(?:${words.map(esc).join('|')})$`);
  return (name) => {
    const m = /\.([^.\\/]+)$/.exec(name || '');
    return m ? re.test(m[1].toLowerCase()) : null; // null: the name has no extension
  };
}

// Sites Haul will not take downloads from. Empty in the developer build; the Chrome Web Store
// build (store/chrome/pack.py) fills it in, because the store does not allow YouTube downloaders.
const BLOCKED_SITES = null;
const isBlockedSite = (u) => { try { return !!BLOCKED_SITES && BLOCKED_SITES.test(new URL(u).hostname); } catch { return false; } };
