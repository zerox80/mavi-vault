package de.mavinator.mavinator

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import java.util.Collections

/** Es gibt schon eine Datei mit diesem Namen (wird in Rust zu io::ErrorKind::AlreadyExists). */
class SafExists(path: String) : IOException(path)

/**
 * Tresor-Ordner auf USB-Laufwerken und SD-Karten.
 *
 * Android gibt Apps für solche Laufwerke keine Pfade, auch nicht mit „Zugriff auf alle Dateien“,
 * sondern nur Dokument-URIs (Storage Access Framework). Der Rust-Kern ruft diese Funktionen über
 * JNI auf (app/rust/src/saf.rs). Dateiinhalte liest und schreibt er selbst über die
 * Dateideskriptoren, die [open] und [create] liefern.
 *
 * Ein Ort (`base`) ist die Dokument-URI eines Ordners in einem freigegebenen Baum, `rel` ein mit
 * `/` getrennter Pfad darunter. Beim Anbieter com.android.externalstorage.documents lautet die
 * Dokument-ID „<Laufwerk>:<Pfad>“, Kinder lassen sich deshalb ohne Suche adressieren.
 */
object Saf {
    private lateinit var resolver: ContentResolver

    /** Ordner, die es sicher schon gibt; spart Abfragen beim Anlegen vieler Dateien. */
    private val knownDirs: MutableSet<String> = Collections.synchronizedSet(HashSet())

    fun init(context: Context) {
        resolver = context.applicationContext.contentResolver
        // Dieselbe Bibliothek, die Flutter für den Rust-Kern lädt; hier nur, damit Rust die
        // Java-VM kennt und diese Klasse aufrufen kann.
        System.loadLibrary("mavinator_bridge")
        nativeInit()
    }

    @JvmStatic
    external fun nativeInit()

    // ---- Orte ----------------------------------------------------------------------------------

    /** Dokument-Ort für einen Ordner, den der Benutzer als Baum freigegeben hat. */
    fun locationOfTree(tree: Uri): String =
        DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree)).toString()

    private fun childId(parentId: String, rel: String): String = when {
        rel.isEmpty() -> parentId
        parentId.endsWith(":") -> parentId + rel
        else -> "$parentId/$rel"
    }

    private fun uri(base: String, rel: String): Uri {
        val b = Uri.parse(base)
        return DocumentsContract.buildDocumentUriUsingTree(b, childId(DocumentsContract.getDocumentId(b), rel))
    }

    private fun idOf(u: Uri): String = DocumentsContract.getDocumentId(u)

    private fun split(rel: String): Pair<String, String> {
        val i = rel.lastIndexOf('/')
        return if (i < 0) "" to rel else rel.substring(0, i) to rel.substring(i + 1)
    }

    private fun exists(u: Uri): Boolean = try {
        resolver.query(u, arrayOf(Document.COLUMN_DOCUMENT_ID), null, null, null)?.use { it.moveToFirst() } ?: false
    } catch (e: Exception) {
        // Fehlende Dokumente meldet der Anbieter je nach Version als Ausnahme.
        false
    }

    /** Ausnahme beim Zugriff auf [u]: Fehlt das Dokument, wird daraus FileNotFoundException. */
    private fun explain(u: Uri, e: Exception): Exception =
        if (e is FileNotFoundException || exists(u)) e else FileNotFoundException(idOf(u))

    /** Legt die Ordner von [dir] an, falls nötig, und liefert die URI des letzten. */
    @Synchronized
    private fun mkdirs(base: String, dir: String): Uri {
        var rel = ""
        var cur = uri(base, "")
        for (part in dir.split('/').filter { it.isNotEmpty() }) {
            rel = if (rel.isEmpty()) part else "$rel/$part"
            val next = uri(base, rel)
            val key = idOf(next)
            if (!knownDirs.contains(key)) {
                if (!exists(next)) {
                    val made = DocumentsContract.createDocument(resolver, cur, Document.MIME_TYPE_DIR, part)
                        ?: throw IOException("Ordner „$rel“ konnte nicht angelegt werden")
                    if (idOf(made) != key) {
                        DocumentsContract.deleteDocument(resolver, made)
                        throw IOException("Ordner „$rel“ konnte nicht angelegt werden (Name belegt)")
                    }
                }
                knownDirs.add(key)
            }
            cur = next
        }
        return cur
    }

    private fun newFile(parent: Uri, target: Uri, name: String): Uri {
        val made = DocumentsContract.createDocument(resolver, parent, "application/octet-stream", name)
            ?: throw IOException("„$name“ konnte nicht angelegt werden")
        if (idOf(made) != idOf(target)) {
            // Der Anbieter hat den Namen geändert, weil es ihn schon gab („x (1)“).
            DocumentsContract.deleteDocument(resolver, made)
            throw SafExists(idOf(target))
        }
        return made
    }

    // ---- Von Rust aufgerufen -------------------------------------------------------------------

    /** Öffnet eine Datei und gibt den Dateideskriptor ab (Rust schließt ihn). */
    @JvmStatic
    fun open(base: String, rel: String, mode: String): Int {
        val u = uri(base, rel)
        try {
            val pfd = resolver.openFileDescriptor(u, mode) ?: throw FileNotFoundException(idOf(u))
            return pfd.detachFd()
        } catch (e: Exception) {
            throw explain(u, e)
        }
    }

    /** Legt eine neue Datei an (Fehler, wenn es sie gibt) samt Ordnern und öffnet sie zum Schreiben. */
    @JvmStatic
    fun create(base: String, rel: String): Int {
        val (dir, name) = split(rel)
        val parent = mkdirs(base, dir)
        val target = uri(base, rel)
        if (exists(target)) throw SafExists(rel)
        val made = newFile(parent, target, name)
        val pfd = resolver.openFileDescriptor(made, "w") ?: throw IOException("„$rel“ lässt sich nicht öffnen")
        return pfd.detachFd()
    }

    /**
     * Ersetzt eine kleine Datei: erst vollständig als „.<Name>.tmp“ schreiben, dann das Original
     * löschen und umbenennen. Ein Dokument-Anbieter kann nicht atomar ersetzen; bricht es genau
     * dazwischen ab, liegt der neue Inhalt in der .tmp-Datei (und der Tresor-Kopf hat seine .bak).
     */
    @JvmStatic
    fun replace(base: String, rel: String, data: ByteArray) {
        val (dir, name) = split(rel)
        val parent = mkdirs(base, dir)
        val tmpName = ".$name.tmp"
        val tmp = uri(base, if (dir.isEmpty()) tmpName else "$dir/$tmpName")
        if (exists(tmp)) DocumentsContract.deleteDocument(resolver, tmp)
        val made = newFile(parent, tmp, tmpName)
        (resolver.openFileDescriptor(made, "w") ?: throw IOException("„$rel“ lässt sich nicht schreiben")).use { pfd ->
            val out = FileOutputStream(pfd.fileDescriptor)
            out.write(data)
            out.flush()
            out.fd.sync()
        }
        val target = uri(base, rel)
        if (exists(target)) DocumentsContract.deleteDocument(resolver, target)
        val renamed = DocumentsContract.renameDocument(resolver, made, name) ?: made
        if (idOf(renamed) != idOf(target)) throw IOException("„$rel“ konnte nicht ersetzt werden")
    }

    /** Löscht eine Datei oder einen Ordner samt Inhalt. */
    @JvmStatic
    fun remove(base: String, rel: String) {
        val u = uri(base, rel)
        try {
            if (!DocumentsContract.deleteDocument(resolver, u)) throw IOException("„$rel“ konnte nicht gelöscht werden")
        } catch (e: Exception) {
            throw explain(u, e)
        }
        val id = idOf(u)
        synchronized(knownDirs) { knownDirs.removeAll { it == id || it.startsWith("$id/") } }
    }

    /** Namen der Einträge eines Ordners; leer, wenn es ihn nicht gibt. */
    @JvmStatic
    fun list(base: String, rel: String): Array<String> {
        val u = uri(base, rel)
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(u, idOf(u))
        return try {
            resolver.query(children, arrayOf(Document.COLUMN_DISPLAY_NAME), null, null, null)?.use { c ->
                Array(c.count) { i ->
                    c.moveToPosition(i)
                    c.getString(0)
                }
            } ?: emptyArray()
        } catch (e: Exception) {
            if (exists(u)) throw e else emptyArray()
        }
    }

    /** Gibt es den Ordner bzw. die Datei? */
    @JvmStatic
    fun exists(base: String, rel: String): Boolean = exists(uri(base, rel))

    /** Legt einen Ordner an (samt Zwischenordnern), falls es ihn noch nicht gibt. */
    @JvmStatic
    fun mkdir(base: String, rel: String) {
        mkdirs(base, rel)
    }

    /** Ort eines Unterordners. */
    @JvmStatic
    fun child(base: String, rel: String): String = uri(base, rel).toString()
}
