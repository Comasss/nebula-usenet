// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

package com.nebula.downloader

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import java.io.File
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger

/**
 * Los .nzb y enlaces que otras apps abren con Nebula o comparten con ella, hasta que la interfaz los recoge.
 * Los archivos se copian en un hilo aparte: uno que está en la nube puede tardar lo que tarde en bajar.
 */
object Inbox {
  private val worker = Executors.newSingleThreadExecutor()
  private val copying = AtomicInteger()
  private val files = mutableListOf<String>()
  private val urls = mutableListOf<String>()
  private val errors = mutableListOf<String>()

  /** `errors`: por qué no se han podido leer los que faltan. */
  class Content(val files: List<String>, val urls: List<String>, val errors: List<String>, val more: Boolean)

  /** Lo que haya llegado. `more`: aún se está copiando algo, hay que volver a preguntar. */
  @Synchronized
  fun collect(): Content {
    // Primero si queda algo: lo que acabe entretanto ya está en la lista o se pedirá después.
    val more = copying.get() > 0
    val got = Content(files.toList(), urls.toList(), errors.toList(), more)
    files.clear()
    urls.clear()
    errors.clear()
    return got
  }

  fun take(context: Context, intent: Intent) {
    val uris = mutableListOf<Uri>()
    when (intent.action) {
      Intent.ACTION_VIEW -> intent.data?.let { uris.add(it) }
      Intent.ACTION_SEND -> {
        @Suppress("DEPRECATION")
        intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)?.let { uris.add(it) }
        intent.getStringExtra(Intent.EXTRA_TEXT)?.let { text ->
          Regex("https?://\\S+").findAll(text).forEach { add(urls, it.value) }
        }
      }
      Intent.ACTION_SEND_MULTIPLE -> {
        @Suppress("DEPRECATION")
        intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)?.let { uris.addAll(it) }
      }
      else -> return
    }
    for (uri in uris) {
      if (uri.scheme == "http" || uri.scheme == "https") {
        add(urls, uri.toString())
        continue
      }
      copying.incrementAndGet()
      worker.execute {
        try {
          copyIn(context, uri)?.let { add(files, it) }
        } finally {
          copying.decrementAndGet()
        }
      }
    }
    // Que no se vuelva a procesar al recrear la actividad.
    intent.action = Intent.ACTION_MAIN
  }

  @Synchronized
  private fun add(list: MutableList<String>, value: String) {
    list.add(value)
  }

  /** Cada archivo, en su carpeta: puede haber dos con el mismo nombre. El motor la borra cuando lo ha leído. */
  private fun copyIn(context: Context, uri: Uri): String? {
    val dir = File(File(context.filesDir, "incoming"), UUID.randomUUID().toString())
    return try {
      var name = "nebula.nzb"
      if (uri.scheme == "content") {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
          if (c.moveToFirst() && !c.isNull(0)) name = c.getString(0)
        }
      } else {
        uri.lastPathSegment?.let { name = it.substringAfterLast('/') }
      }
      name = name.replace(Regex("[\\\\/:*?\"<>|]"), "_").ifBlank { "nebula.nzb" }
      dir.mkdirs()
      val out = File(dir, name)
      context.contentResolver.openInputStream(uri)?.use { input ->
        out.outputStream().use { input.copyTo(it) }
      } ?: throw Exception("empty")
      out.absolutePath
    } catch (e: Exception) {
      dir.deleteRecursively()
      add(errors, e.message ?: e.toString())
      null
    }
  }
}
