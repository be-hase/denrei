package dev.hsbrysk.denrei.ui

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.net.Uri
import android.text.format.Formatter
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import dev.hsbrysk.denrei.model.ConnectionFailed
import dev.hsbrysk.denrei.model.FileData
import dev.hsbrysk.denrei.model.HostConnection
import dev.hsbrysk.denrei.model.NamedFile
import dev.hsbrysk.denrei.model.ReplyFiles
import dev.hsbrysk.denrei.model.TransferRefused
import dev.hsbrysk.denrei.model.Trouble
import dev.hsbrysk.denrei.model.userText
import dev.hsbrysk.denrei.tr
import java.io.ByteArrayInputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.runBlocking

// The pages and images on the Mac that a reply names (docs/spec/07-ios-app.md#files-a-reply-names).

/** Under the reply: each opens on the whole screen. */
@Composable
fun FileCards(reply: ReplyFiles, host: HostConnection) {
    var viewing by remember { mutableStateOf<NamedFile?>(null) }
    val context = LocalContext.current
    Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(8.dp)) {
        for (file in reply.files) {
            Surface(
                { viewing = file }, Modifier.fillMaxWidth(), shape = RoundedCornerShape(12.dp),
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
            ) {
                Row(Modifier.padding(12.dp), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
                    Icon(if (file.page) Icons.Default.Language else Icons.Default.Image, null, tint = MaterialTheme.colorScheme.primary)
                    Column(Modifier.weight(1f)) {
                        Text(file.name, maxLines = 2, overflow = TextOverflow.MiddleEllipsis, style = MaterialTheme.typography.titleSmall)
                        val kind = when (file.mime) {
                            "text/html" -> "HTML"
                            "image/svg+xml" -> "SVG"
                            else -> tr("Image")
                        }
                        Text(
                            "$kind · ${Formatter.formatShortFileSize(context, file.bytes)}",
                            color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    Icon(Icons.AutoMirrored.Default.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.outline)
                }
            }
        }
    }
    viewing?.let { file ->
        if (file.page) {
            PageSheet(file, reply, host) { viewing = null }
        } else {
            ImageViewer(file.path, file.name, null, { host.file(reply, file.path).data }) { viewing = null }
        }
    }
}

/** Why a file didn't come. */
private fun reason(e: Trouble) = when {
    e is TransferRefused && e.code == "not_found" -> tr("The Mac no longer has this file.")
    e is TransferRefused && e.code == "too_large" -> tr("The file is too large to open here.")
    e is TransferRefused && e.code == "busy" -> tr("The Mac couldn't read the file. It may be asking at the Mac for access to it.")
    e is ConnectionFailed -> tr("Not connected to the Mac.")
    else -> e.userText
}

private sealed interface PageState {
    data object Loading : PageState
    data object Shown : PageState
    data class Failed(val why: String) : PageState
}

/** A page on the Mac, as it is there now. */
@Composable
private fun PageSheet(file: NamedFile, reply: ReplyFiles, host: HostConnection, onDismiss: () -> Unit) {
    val context = LocalContext.current
    var state by remember { mutableStateOf<PageState>(PageState.Loading) }
    val page = remember { Page(context, file.name, { host.file(reply, file.path, it) }) { state = it } }
    DisposableEffect(page) { onDispose { page.close() } }
    FullSheet(
        file.name, onDismiss,
        actions = {
            IconButton(page::load, enabled = state != PageState.Loading) { Icon(Icons.Default.Refresh, tr("Reload")) }
        },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding), Alignment.Center) {
            page.view?.let { view ->
                key(view) { AndroidView({ view }, Modifier.fillMaxSize().alpha(if (state == PageState.Shown) 1f else 0f)) }
            }
            when (val now = state) {
                PageState.Loading -> CircularProgressIndicator()
                PageState.Shown -> {}
                is PageState.Failed -> Column(Modifier.padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                    Text(tr("Couldn't open the file"), style = MaterialTheme.typography.titleMedium)
                    Text(now.why, color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = TextAlign.Center)
                }
            }
        }
    }
}

/**
 * A web view that shows one page of the Mac's. The page and the files beside it come over the
 * channel, under an address of their own that is nowhere on the web; what the page takes from the
 * web, the web view loads itself. It has no part in the app, keeps nothing, and leads nowhere else:
 * a link opens in the browser.
 */
private class Page(
    private val context: Context,
    name: String,
    /** Gets the page (null), or a file it needs, by its path from the page's directory. */
    private val fetch: suspend (String?) -> FileData,
    private val tell: (PageState) -> Unit,
) {
    /** `.invalid` names nothing on the web. Another one each time, so no page sees what another stored. */
    private val host = "${UUID.randomUUID()}.invalid"
    private val url: Uri = Uri.Builder().scheme("https").authority(host).appendPath(name).build()
    private val job = Job()
    private var failed = false

    /** None after its process ended: that one shows nothing more. */
    var view by mutableStateOf<WebView?>(null)
        private set

    @SuppressLint("SetJavaScriptEnabled")
    private fun webView() = WebView(context).apply {
        layoutParams = ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            setGeolocationEnabled(false)
            // It asks Google about the addresses a page loads.
            safeBrowsingEnabled = false
            cacheMode = WebSettings.LOAD_NO_CACHE
            // A page not made for a phone shows whole, to zoom into.
            useWideViewPort = true
            loadWithOverviewMode = true
            builtInZoomControls = true
            displayZoomControls = false
        }
        webViewClient = Client()
        webChromeClient = object : WebChromeClient() {
            override fun onPermissionRequest(request: PermissionRequest) = request.deny()
        }
    }

    init {
        // What a page stored that was open when the app ended.
        if (!swept) sweep()
        swept = true
        // The app has no other web view.
        CookieManager.getInstance().setAcceptCookie(false)
        load()
    }

    fun load() {
        failed = false
        tell(PageState.Loading)
        (view ?: webView().also { view = it }).loadUrl(url.toString())
    }

    fun close() {
        job.cancel()
        view?.destroy()
        sweep()
    }

    private fun sweep() = WebStorage.getInstance().deleteAllData()

    private fun fail(why: String) {
        failed = true
        tell(PageState.Failed(why))
    }

    private inner class Client : WebViewClient() {
        /** On a thread of the web view's, which waits for the file. */
        override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
            val whole = request.isForMainFrame && request.url.host == host && request.url.path == url.path
            // A form it sends elsewhere: shouldOverrideUrlLoading isn't asked. With this, the page stays.
            if (request.isForMainFrame && !whole) return empty(204, "No Content")
            if (request.url.host != host) return null
            val asset = if (whole) null else request.url.path?.trimStart('/').orEmpty()
            return try {
                val file = runBlocking(job + Dispatchers.Main) { fetch(asset) }
                val text = file.mime.startsWith("text/") || file.mime == "image/svg+xml"
                WebResourceResponse(
                    file.mime, if (text && isUtf8(file.data)) "utf-8" else null, 200, "OK",
                    mapOf("Cache-Control" to "no-store"), ByteArrayInputStream(file.data),
                )
            } catch (e: Exception) {
                if (whole && e is Trouble) view.post { fail(reason(e)) }
                empty(404, "Not Found")
            }
        }

        private fun empty(status: Int, why: String) =
            WebResourceResponse("text/plain", "utf-8", status, why, emptyMap(), ByteArrayInputStream(ByteArray(0)))

        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            // A frame in the page.
            if (!request.isForMainFrame) return false
            if (request.hasGesture() && request.url.host != host && request.url.scheme in listOf("http", "https", "mailto")) {
                try {
                    context.startActivity(Intent(Intent.ACTION_VIEW, request.url).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                } catch (_: ActivityNotFoundException) {
                    // Nothing here opens it.
                }
            }
            return true
        }

        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
            failed = false
        }

        override fun onPageCommitVisible(view: WebView, url: String?) {
            if (!failed) tell(PageState.Shown)
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            (view.parent as? ViewGroup)?.removeView(view)
            view.destroy()
            this@Page.view = null
            fail(tr("The page stopped. It may be too heavy for this device."))
            return true
        }
    }

    private companion object {
        /** Whether storage was emptied since the app started. */
        var swept = false

        fun isUtf8(data: ByteArray) = try {
            Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(data))
            true
        } catch (_: CharacterCodingException) {
            false
        }
    }
}
