package app.haul.downloader

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.webkit.WebView
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import org.json.JSONObject

class MainActivity : TauriActivity() {
  private var webViewRef: WebView? = null
  private val pendingShares = mutableListOf<String>()

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    requestHelpfulPermissions()
    captureIntent(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    captureIntent(intent)
    flushPendingShares()
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    webViewRef = webView
    // Deliver any cold-start Share / Magnet intent once the page finishes mounting
    webView.postDelayed({ flushPendingShares() }, 900)
  }

  private fun captureIntent(intent: Intent?) {
    if (intent == null) return
    val text: String? = when (intent.action) {
      Intent.ACTION_SEND -> intent.getStringExtra(Intent.EXTRA_TEXT)
      Intent.ACTION_VIEW -> intent.dataString
      else -> null
    }
    if (!text.isNullOrBlank()) {
      pendingShares.add(text)
    }
  }

  private fun flushPendingShares() {
    val wv = webViewRef ?: return
    if (pendingShares.isEmpty()) return
    val batch = pendingShares.toList()
    pendingShares.clear()
    wv.post {
      for (raw in batch) {
        val quoted = JSONObject.quote(raw)
        val js = "(function(t){if(typeof window.__haulShareUrl==='function'){window.__haulShareUrl(t);}else{(window.__haulPendingShares=window.__haulPendingShares||[]).push(t);}})($quoted);"
        wv.evaluateJavascript(js, null)
      }
    }
  }

  private fun requestHelpfulPermissions() {
    val wanted = mutableListOf<String>()
    if (Build.VERSION.SDK_INT >= 33) {
      wanted.add(Manifest.permission.POST_NOTIFICATIONS)
    }
    if (Build.VERSION.SDK_INT <= 29) {
      wanted.add(Manifest.permission.WRITE_EXTERNAL_STORAGE)
      wanted.add(Manifest.permission.READ_EXTERNAL_STORAGE)
    }
    val missing = wanted.filter {
      ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
    }
    if (missing.isNotEmpty()) {
      ActivityCompat.requestPermissions(this, missing.toTypedArray(), 1001)
    }
  }
}
