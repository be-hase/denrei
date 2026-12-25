package dev.hsbrysk.denrei.ui

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import dev.hsbrysk.denrei.model.Log
import dev.hsbrysk.denrei.tr
import java.util.concurrent.Executors
import kotlinx.coroutines.awaitCancellation

@Composable
fun hasCamera(): Boolean {
    val context = LocalContext.current
    return remember { context.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) }
}

/** The camera, reading QR codes until one is a denrei link. */
@Composable
fun QrScanner(found: (String) -> Unit) {
    val context = LocalContext.current
    fun granted() = ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
    var allowed by remember { mutableStateOf(granted()) }
    var answered by remember { mutableStateOf(false) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        allowed = it
        answered = true
    }
    LaunchedEffect(Unit) { if (!allowed) ask.launch(Manifest.permission.CAMERA) }
    // Turned on in the settings meanwhile.
    LifecycleResumeEffect(Unit) {
        allowed = granted()
        onPauseOrDispose {}
    }
    Surface(
        Modifier.fillMaxWidth().height(300.dp).padding(horizontal = 16.dp), RoundedCornerShape(16.dp),
        MaterialTheme.colorScheme.surfaceContainer,
    ) {
        if (allowed) {
            Camera(found)
        } else if (answered) {
            Column(Modifier.padding(16.dp)) {
                Quiet(tr("denrei can't use the camera. Allow it in Android's settings, or paste the link below."))
                SmallButton(tr("Open Settings")) {
                    context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)))
                }
            }
        }
    }
}

@Composable
private fun Camera(found: (String) -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val report by rememberUpdatedState(found)
    val view = remember { PreviewView(context).apply { implementationMode = PreviewView.ImplementationMode.COMPATIBLE } }
    AndroidView({ view }, Modifier.fillMaxSize())
    LaunchedEffect(owner) {
        val reader = Executors.newSingleThreadExecutor()
        val provider = ProcessCameraProvider.awaitInstance(context)
        val preview = Preview.Builder().build().apply { surfaceProvider = view.surfaceProvider }
        val size = ResolutionSelector.Builder().setResolutionStrategy(
            ResolutionStrategy(android.util.Size(1280, 720), ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER),
        ).build()
        val frames = ImageAnalysis.Builder().setResolutionSelector(size).build()
        var done = false
        frames.setAnalyzer(reader) { frame ->
            val text = frame.use(::read)
            if (text?.startsWith("denrei://pair") == true) {
                view.post {
                    if (!done) {
                        done = true
                        report(text)
                    }
                }
            }
        }
        try {
            val camera = listOf(CameraSelector.DEFAULT_BACK_CAMERA, CameraSelector.DEFAULT_FRONT_CAMERA).find(provider::hasCamera)
            if (camera != null) provider.bindToLifecycle(owner, camera, preview, frames)
            awaitCancellation()
        } catch (e: IllegalArgumentException) {
            Log.add("the camera can't be used: $e")
        } finally {
            provider.unbind(preview, frames)
            reader.shutdown()
        }
    }
}

private fun read(frame: ImageProxy): String? {
    val plane = frame.planes[0]
    val bytes = ByteArray(plane.buffer.remaining()).also { plane.buffer.get(it) }
    val source = PlanarYUVLuminanceSource(
        bytes, plane.rowStride, bytes.size / plane.rowStride, 0, 0,
        minOf(frame.width, plane.rowStride), minOf(frame.height, bytes.size / plane.rowStride), false,
    )
    val hints = mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE))
    // On a dark page, the code may be drawn light on dark.
    return listOf(source, source.invert()).firstNotNullOfOrNull {
        try {
            QRCodeReader().decode(BinaryBitmap(HybridBinarizer(it)), hints).text
        } catch (_: ReaderException) {
            null
        }
    }
}
