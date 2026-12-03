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

/** A file with this name already exists (becomes io::ErrorKind::AlreadyExists in Rust). */
class SafExists(path: String) : IOException(path)

/**
 * Vault folders on USB drives and SD cards.
 *
 * For such drives Android gives apps no paths, not even with "All files access", only
 * document URIs (Storage Access Framework). The Rust core calls these functions through JNI
 * (app/rust/src/saf.rs). It reads and writes file contents itself through the file
 * descriptors that [open] and [create] return.
 *
 * A location (`base`) is the document URI of a folder in a granted tree, `rel` a
 * `/`-separated path below it. With the provider com.android.externalstorage.documents the
 * document ID is "<drive>:<path>", so children can be addressed without a lookup.
 */
object Saf {
    private lateinit var resolver: ContentResolver

    /** Folders that certainly exist already; saves queries when creating many files. */
    private val knownDirs: MutableSet<String> = Collections.synchronizedSet(HashSet())

    fun init(context: Context) {
        resolver = context.applicationContext.contentResolver
        // The same library that Flutter loads for the Rust core; loaded here only so that Rust
        // knows the Java VM and can call this class.
        System.loadLibrary("mavinator_bridge")
        nativeInit()
    }

    @JvmStatic
    external fun nativeInit()

    // ---- Locations -----------------------------------------------------------------------------

    /** Document location for a folder that the user has granted as a tree. */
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
        // Depending on the version, the provider reports missing documents as an exception.
        false
    }

    /** Exception when accessing [u]: a missing document becomes FileNotFoundException. */
    private fun explain(u: Uri, e: Exception): Exception =
        if (e is FileNotFoundException || exists(u)) e else FileNotFoundException(idOf(u))

    /** Creates the folders of [dir] if needed and returns the URI of the last one. */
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
                        ?: throw IOException("Could not create folder \"$rel\"")
                    if (idOf(made) != key) {
                        DocumentsContract.deleteDocument(resolver, made)
                        throw IOException("Could not create folder \"$rel\" (name taken)")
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
            ?: throw IOException("Could not create \"$name\"")
        if (idOf(made) != idOf(target)) {
            // The provider changed the name because it already existed ("x (1)").
            DocumentsContract.deleteDocument(resolver, made)
            throw SafExists(idOf(target))
        }
        return made
    }

    // ---- Called from Rust ----------------------------------------------------------------------

    /** Opens a file and hands over the file descriptor (Rust closes it). */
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

    /** Creates a new file (error if it exists) including its folders and opens it for writing. */
    @JvmStatic
    fun create(base: String, rel: String): Int {
        val (dir, name) = split(rel)
        val parent = mkdirs(base, dir)
        val target = uri(base, rel)
        if (exists(target)) throw SafExists(rel)
        val made = newFile(parent, target, name)
        val pfd = resolver.openFileDescriptor(made, "w") ?: throw IOException("Cannot open \"$rel\"")
        return pfd.detachFd()
    }

    /**
     * Replaces a small file: first write it completely as ".<name>.tmp", then delete the original
     * and rename. A document provider cannot replace atomically; if it aborts exactly in between,
     * the new content is in the .tmp file (and the vault header has its .bak).
     */
    @JvmStatic
    fun replace(base: String, rel: String, data: ByteArray) {
        val (dir, name) = split(rel)
        val parent = mkdirs(base, dir)
        val tmpName = ".$name.tmp"
        val tmp = uri(base, if (dir.isEmpty()) tmpName else "$dir/$tmpName")
        if (exists(tmp)) DocumentsContract.deleteDocument(resolver, tmp)
        val made = newFile(parent, tmp, tmpName)
        (resolver.openFileDescriptor(made, "w") ?: throw IOException("Cannot write \"$rel\"")).use { pfd ->
            val out = FileOutputStream(pfd.fileDescriptor)
            out.write(data)
            out.flush()
            out.fd.sync()
        }
        val target = uri(base, rel)
        if (exists(target)) DocumentsContract.deleteDocument(resolver, target)
        val renamed = DocumentsContract.renameDocument(resolver, made, name) ?: made
        if (idOf(renamed) != idOf(target)) throw IOException("Could not replace \"$rel\"")
    }

    /** Deletes a file or a folder including its contents. */
    @JvmStatic
    fun remove(base: String, rel: String) {
        val u = uri(base, rel)
        try {
            if (!DocumentsContract.deleteDocument(resolver, u)) throw IOException("Could not delete \"$rel\"")
        } catch (e: Exception) {
            throw explain(u, e)
        }
        val id = idOf(u)
        synchronized(knownDirs) { knownDirs.removeAll { it == id || it.startsWith("$id/") } }
    }

    /** Names of the entries of a folder; empty if it does not exist. */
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

    /** Does the folder or file exist? */
    @JvmStatic
    fun exists(base: String, rel: String): Boolean = exists(uri(base, rel))

    /** Creates a folder (including intermediate folders) if it does not exist yet. */
    @JvmStatic
    fun mkdir(base: String, rel: String) {
        mkdirs(base, rel)
    }

    /** Location of a subfolder. */
    @JvmStatic
    fun child(base: String, rel: String): String = uri(base, rel).toString()
}
