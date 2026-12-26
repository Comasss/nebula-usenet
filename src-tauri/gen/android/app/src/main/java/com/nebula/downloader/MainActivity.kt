// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

package com.nebula.downloader

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

/** Con qué nombre guarda Tauri el número de la ventana en el `Intent` (WryActivity.kt). */
private const val WINDOW_ID = "__wryActivityId"

/** Le dice al motor cómo está la ventana (android.rs). */
object WindowState {
  const val OPEN = 0
  const val CLOSED = 1
  /** Abriéndose o cerrándose. */
  const val BUSY = 2

  @JvmStatic external fun set(state: Int)
}

/**
 * La ventana de Nebula. Al quitarla de Recientes, Android la destruye y Tauri cerraría la app entera,
 * aunque el servicio en primer plano esté para que las descargas sigan. Si hay descargas, se le dice que es un
 * cambio de configuración (como girar el móvil): lo suyo se conserva, y la siguiente ventana, que lleva el mismo
 * número, vuelve a cargar la interfaz.
 */
class MainActivity : TauriActivity() {
  private var stays = false

  override fun isChangingConfigurations() = stays || super.isChangingConfigurations()

  override fun onDestroy() {
    if (KeepAliveService.running && !super.isChangingConfigurations()) {
      stays = true
      closedId = id
      // Que la interfaz que ya no se ve no siga gastando.
      webView?.loadUrl("about:blank")
    }
    if (current === this) {
      current = null
      webView = null
    }
    WindowState.set(WindowState.BUSY)
    super.onDestroy()
    WindowState.set(WindowState.CLOSED)
  }

  override fun onWebViewCreate(webView: WebView) {
    Companion.webView = webView
    WindowState.set(WindowState.OPEN)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    Inbox.take(applicationContext, intent)
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    closedId?.let {
      intent.putExtra(WINDOW_ID, it)
      WindowState.set(WindowState.BUSY)
      // Para las pruebas (dev/android-test.mjs): un móvil al que le cuesta abrir la ventana.
      if (BuildConfig.DEBUG) Thread.sleep(intent.getIntExtra("nebula.slow", 0).toLong())
    }
    closedId = null
    current = this
    // Barras del sistema siempre con iconos claros: Nebula es oscura aunque el móvil esté en modo claro.
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
    window.decorView.setBackgroundColor(0xFF090A0F.toInt())

    // Al volver desde Recientes, Android entrega otra vez lo que se abrió en su día.
    if (savedInstanceState == null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0) {
      Inbox.take(applicationContext, intent)
    }

    // Android dibuja la app bajo las barras del sistema: la interfaz se aparta de ellas (y del
    // teclado) con un margen, y el fondo oscuro de la ventana rellena lo que queda detrás.
    val content = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { v, insets ->
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
      val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
      v.setPadding(bars.left, bars.top, bars.right, maxOf(bars.bottom, ime.bottom))
      WindowInsetsCompat.CONSUMED
    }

    // Avisos de descargas terminadas (Android 13+ pide permiso).
    if (Build.VERSION.SDK_INT >= 33 &&
      ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    ) {
      ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
    }
  }

  companion object {
    /** La ventana abierta, si hay una, y su web. */
    var current: Activity? = null
      private set
    var webView: WebView? = null
      private set

    /** El número de la que se cerró con descargas en marcha. */
    private var closedId: Int? = null
  }
}
