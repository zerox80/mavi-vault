package de.mavinator.mavinator

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.storage.StorageManager
import android.provider.DocumentsContract
import android.provider.Settings
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.File

/**
 * Speicherzugriff für die App.
 *
 * Der Rust-Kern arbeitet mit normalen Pfaden (ein Tresor ist ein Ordner mit vielen Dateien).
 * Deshalb braucht die App unter Android „Zugriff auf alle Dateien“ und eine Ordnerauswahl, die
 * den gewählten Ordner in einen echten Pfad übersetzt – auch auf USB-Laufwerken und SD-Karten.
 * Das Flutter-Plugin file_selector kann das nur für den internen Speicher.
 */
class MainActivity : FlutterActivity() {
    private var pendingPick: MethodChannel.Result? = null
    private var pendingAccess: MethodChannel.Result? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        Saf.init(this)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "mavinator/storage")
            .setMethodCallHandler(::onCall)
    }

    private fun onCall(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "hasAllFilesAccess" -> result.success(hasAllFilesAccess())
            "requestAllFilesAccess" -> requestAllFilesAccess(result)
            "pickDirectory" -> pickDirectory(result)
            "volumeLabel" -> result.success(volumeLabel(call.arguments as String))
            else -> result.notImplemented()
        }
    }

    private fun hasAllFilesAccess(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED
        }

    private fun requestAllFilesAccess(result: MethodChannel.Result) {
        if (hasAllFilesAccess()) return result.success(true)
        if (pendingAccess != null) return result.error("busy", "Die Anfrage läuft schon.", null)
        pendingAccess = result
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val intent = Intent(
                Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                Uri.parse("package:$packageName"),
            )
            try {
                startActivityForResult(intent, REQ_ACCESS)
            } catch (e: ActivityNotFoundException) {
                // Manche Geräte kennen nur die allgemeine Liste.
                startActivityForResult(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION), REQ_ACCESS)
            }
        } else {
            requestPermissions(
                arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE),
                REQ_ACCESS,
            )
        }
    }

    private fun pickDirectory(result: MethodChannel.Result) {
        if (pendingPick != null) return result.error("busy", "Die Ordnerauswahl ist schon offen.", null)
        pendingPick = result
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).addFlags(
            Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION,
        )
        try {
            startActivityForResult(intent, REQ_PICK)
        } catch (e: ActivityNotFoundException) {
            pendingPick = null
            result.error("no_picker", "Auf diesem Gerät gibt es keine Ordnerauswahl.", null)
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        when (requestCode) {
            REQ_PICK -> {
                val result = pendingPick ?: return
                pendingPick = null
                val uri = data?.data
                if (resultCode != RESULT_OK || uri == null) return result.success(null)
                try {
                    result.success(treeUriToLocation(uri))
                } catch (e: PickError) {
                    result.error("unsupported_folder", e.message, uri.toString())
                }
            }
            REQ_ACCESS -> {
                pendingAccess?.success(hasAllFilesAccess())
                pendingAccess = null
            }
            else -> super.onActivityResult(requestCode, resultCode, data)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        if (requestCode == REQ_ACCESS) {
            pendingAccess?.success(hasAllFilesAccess())
            pendingAccess = null
            return
        }
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    }

    private class PickError(message: String) : Exception(message)

    /**
     * Gewählter Ordner → Ort für den Rust-Kern.
     *
     * Interner Speicher: echter Pfad (dafür gibt es „Zugriff auf alle Dateien“).
     * USB-Laufwerk oder SD-Karte: Android gibt Apps dort keine Pfade. Dann bleibt es bei der
     * Dokument-URI, deren Freigabe dauerhaft gemerkt wird; der Kern greift über [Saf] zu.
     */
    private fun treeUriToLocation(uri: Uri): String {
        if (uri.authority != EXTERNAL_STORAGE) {
            throw PickError(
                "Dieser Ordner liegt nicht direkt auf dem Gerät (z. B. in Google Drive oder einer anderen App). " +
                    "Bitte einen Ordner im internen Speicher, auf der SD-Karte oder auf einem USB-Laufwerk wählen.",
            )
        }
        val id = DocumentsContract.getTreeDocumentId(uri)
        if (id.startsWith("raw:")) return id.removePrefix("raw:")
        val volume = id.substringBefore(':')
        val rel = id.substringAfter(':', "").trim('/')
        val root: File = when (volume) {
            "primary" -> Environment.getExternalStorageDirectory()
            "home" -> Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS)
            else -> {
                contentResolver.takePersistableUriPermission(
                    uri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
                )
                return Saf.locationOfTree(uri)
            }
        }
        return if (rel.isEmpty()) root.path else File(root, rel).path
    }

    /** Anzeigename eines Laufwerks (z. B. „MAVITEST“) anhand seiner Kennung. */
    private fun volumeLabel(uuid: String): String? {
        val sm = getSystemService(StorageManager::class.java)
        return sm.storageVolumes.firstOrNull { it.uuid.equals(uuid, ignoreCase = true) }?.getDescription(this)
    }

    private companion object {
        const val EXTERNAL_STORAGE = "com.android.externalstorage.documents"
        const val REQ_PICK = 0x6d01
        const val REQ_ACCESS = 0x6d02
    }
}
