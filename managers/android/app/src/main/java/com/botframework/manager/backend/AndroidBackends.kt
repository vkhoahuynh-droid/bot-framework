package com.botframework.manager.backend

import android.content.Context
import android.os.Build
import androidx.core.content.pm.PackageInfoCompat
import com.botframework.manager.core.Backend
import com.botframework.manager.core.BackendPreference
import com.botframework.manager.core.BackendProvider
import com.botframework.manager.core.BundledProvider
import com.botframework.manager.core.DeviceInfo
import com.botframework.manager.core.Installed
import com.botframework.manager.core.MANAGER_VERSION
import com.botframework.manager.core.Manifest
import com.botframework.manager.core.ShellDevice
import com.botframework.manager.core.Store
import com.botframework.manager.core.Util
import java.io.File

/** Root first (`su`, MuMu `mu_bak`...), then Shizuku, as the config allows. */
class AndroidBackends(private val onRootProbed: (String?) -> Unit = {}) : BackendProvider {
    override fun resolve(preference: BackendPreference, suPath: String?): Backend? {
        if (preference != BackendPreference.SHIZUKU) {
            val su = RootShell.probe(suPath)
            onRootProbed(su)
            if (su != null) return Backend(ShellDevice(RootShell(su)), su)
        }
        if (preference != BackendPreference.ROOT) {
            ShizukuShell.connect()?.let { return Backend(ShellDevice(it), null) }
        }
        return null
    }
}

class AndroidDevice(private val ctx: Context) : DeviceInfo {
    override fun versionCode(packageName: String): Long? = try {
        PackageInfoCompat.getLongVersionCode(ctx.packageManager.getPackageInfo(packageName, 0))
    } catch (_: Exception) {
        null
    }

    override val abis: List<String> get() = Build.SUPPORTED_ABIS.toList()

    override val deviceName: String get() = "${Build.MANUFACTURER} ${Build.MODEL}".trim().ifEmpty { "local" }
}

/**
 * Bots built into the APK: `jniLibs/arm64-v8a/libbot_<name>.so` (extracted to nativeLibraryDir,
 * where exec is allowed) plus `assets/bundled/<name>/bot.json` and its asset files. The
 * executable and every asset must match the manifest's size and SHA-256.
 */
class AndroidBundled(private val ctx: Context) : BundledProvider {
    override fun bundled(name: String): Installed? {
        if (!Util.isSafeFileName(name)) return null
        val exe = File(ctx.applicationInfo.nativeLibraryDir, "libbot_$name.so")
        if (!exe.isFile) return null
        val manifestBytes = try {
            ctx.assets.open("bundled/$name/${Manifest.MANIFEST_FILE}").use { it.readBytes() }
        } catch (_: Exception) {
            return null
        }
        val m = Manifest.parse(manifestBytes)
        val errors = m.validate(MANAGER_VERSION)
        if (errors.isNotEmpty()) com.botframework.manager.core.fail("bundled $name: ${errors.joinToString("; ")}")
        if (m.name != name) com.botframework.manager.core.fail("bundled $name: manifest is for ${m.name}")
        val p = m.local ?: com.botframework.manager.core.fail("bundled $name: no android-local build")
        Store.checkFile(exe, p.size, p.sha256)
        val dir = File(File(File(ctx.filesDir, "bundled"), name), m.version)
        dir.mkdirs()
        val assets = m.localFiles().filter { it.arg != null }.map { f ->
            val local = File(dir, f.file)
            if (runCatching { Store.checkFile(local, f.size, f.sha256) }.isFailure) {
                ctx.assets.open("bundled/$name/${f.file}").use { input -> Util.writeAtomic(local, input.readBytes()) }
                Store.checkFile(local, f.size, f.sha256)
            }
            f.arg!! to local
        }
        return Installed(m.version, dir, m, exe, assets, source = "bundled")
    }
}
