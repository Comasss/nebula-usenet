// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

package com.nebula.downloader

import android.app.Activity
import android.graphics.Color
import android.util.Size
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.webkit.WebView
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleOwner
import java.util.concurrent.Executors
import zxingcpp.BarcodeReader

/** El fondo de la interfaz (el `backgroundColor` de tauri.conf.json). */
private const val BACKGROUND = 0xFF0A0B10.toInt()

/**
 * Lee un QR con la cámara. La imagen se ve detrás de la interfaz web, que se vuelve transparente y pinta
 * encima el recuadro y el botón de cancelar (TransferDialog.svelte). La lee zxing-cpp en el propio
 * móvil: ni se guarda ni sale de la app.
 */
class QrScanner(private val activity: Activity, private val webView: WebView) {
  // La lectura en curso, si la hay. Solo se toca desde el hilo principal.
  private var current: Reading? = null

  /** Abre la cámara. `done` recibe el texto del QR, nada si se cancela, o el error si no se puede abrir. */
  fun start(done: (String?, Exception?) -> Unit) = activity.runOnUiThread {
    current?.finish()
    current = Reading(done).also { it.open() }
  }

  fun cancel() = activity.runOnUiThread { current?.finish() }

  private inner class Reading(private val done: (String?, Exception?) -> Unit) : ImageAnalysis.Analyzer {
    private val view = PreviewView(activity)
    private val thread = Executors.newSingleThreadExecutor()
    // En Android, zxing-cpp trae apagados sus intentos de más. Sin probar también con la imagen reducida se le
    // escapan muchos de los QR que se ven de cerca.
    private val reader = BarcodeReader(
      BarcodeReader.Options(
        formats = setOf(BarcodeReader.Format.QR_CODE),
        tryHarder = true,
        tryInvert = true,
        tryDownscale = true,
        maxNumberOfSymbols = 1,
      )
    )
    private var provider: ProcessCameraProvider? = null

    fun open() {
      (webView.parent as ViewGroup).addView(view, ViewGroup.LayoutParams(MATCH_PARENT, MATCH_PARENT))
      webView.bringToFront()
      webView.setBackgroundColor(Color.TRANSPARENT)
      val future = ProcessCameraProvider.getInstance(activity)
      future.addListener({
        // Se puede haber cancelado mientras se abría.
        if (current === this) {
          try {
            bind(future.get())
          } catch (e: Exception) {
            finish(error = e)
          }
        }
      }, ContextCompat.getMainExecutor(activity))
    }

    private fun bind(camera: ProcessCameraProvider) {
      provider = camera
      // La trasera; en un equipo que solo tiene la de delante, esa.
      val side = listOf(CameraSelector.DEFAULT_BACK_CAMERA, CameraSelector.DEFAULT_FRONT_CAMERA).firstOrNull { camera.hasCamera(it) }
        ?: throw Exception("No camera")
      val preview = Preview.Builder().build().also { it.surfaceProvider = view.surfaceProvider }
      val size = ResolutionStrategy(Size(1920, 1080), ResolutionStrategy.FALLBACK_RULE_CLOSEST_LOWER_THEN_HIGHER)
      val frames = ImageAnalysis.Builder()
        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
        .setResolutionSelector(ResolutionSelector.Builder().setResolutionStrategy(size).build())
        .build()
      frames.setAnalyzer(thread, this)
      camera.unbindAll()
      camera.bindToLifecycle(activity as LifecycleOwner, side, preview, frames)
    }

    /** Cada imagen de la cámara, en su propio hilo: la vista previa y la interfaz siguen fluidas. */
    override fun analyze(image: ImageProxy) {
      try {
        val text = image.use { reader.read(it) }.firstNotNullOfOrNull { it.text } ?: return
        activity.runOnUiThread { finish(text) }
      } catch (e: Exception) {
        activity.runOnUiThread { finish(error = e) }
      }
    }

    fun finish(text: String? = null, error: Exception? = null) {
      if (current !== this) return
      current = null
      provider?.unbindAll()
      thread.shutdown()
      (view.parent as? ViewGroup)?.removeView(view)
      webView.setBackgroundColor(BACKGROUND)
      done(text, error)
    }
  }
}
