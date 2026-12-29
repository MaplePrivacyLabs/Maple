package cloud.opensecret.maple.work

import android.app.Application
import android.os.Build
import android.widget.Toast
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult
import androidx.activity.enableEdgeToEdge
import androidx.activity.SystemBarStyle
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.maple_work_mobile.Deployment
import uniffi.maple_work_mobile.WorkCore
import uniffi.maple_work_mobile.installWorkVault
import uniffi.maple_work_mobile.startWork
import uniffi.maple_work_mobile.installPageReader

class WorkApplication : Application() {
    private val client = lazy { WorkClient(this) }
    internal val work by client

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // A routine app switch (UI_HIDDEN) should keep warm chats intact.
        if (!client.isInitialized()) return
        if (level >= android.content.ComponentCallbacks2.TRIM_MEMORY_BACKGROUND ||
            level in android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW until
                android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN
        ) work.memoryPressure()
    }

    private external fun initializeTrust()

    internal suspend fun connect(): WorkCore? = withContext(Dispatchers.IO) {
        val lane = when (packageName) {
            "cloud.opensecret.maple.agent.native_local" -> Deployment.LOCAL
            "cloud.opensecret.maple.agent.native_dev_relay" -> Deployment.DEV_RELAY
            "cloud.opensecret.maple.agent.dev" -> Deployment.DEV
            else -> return@withContext null
        }
        System.loadLibrary("maple_work_mobile")
        initializeTrust()
        val directory = noBackupFilesDir.canonicalPath
        if (!installWorkVault(DeviceVault(this@WorkApplication), directory)) return@withContext null
        installPageReader(DevicePageReader(this@WorkApplication))
        startWork(lane)
    }
}

class MainActivity : ComponentActivity() {
    private val work by lazy { (application as WorkApplication).work }

    private val createDocument = registerForActivityResult(StartActivityForResult()) { result ->
        work.exports.finish(result.data?.data?.takeIf { result.resultCode == RESULT_OK })
    }

    internal fun saveCopy(preview: PreviewState) = work.exports.begin(preview) { createDocument.launch(it) }

    override fun onCreate(savedInstanceState: Bundle?) {
        if (Build.VERSION.SDK_INT >= 33) setRecentsScreenshotEnabled(false)
        if (BuildConfig.FLAVOR != "local" || Build.VERSION.SDK_INT < 33) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // Compose draws the same mark underneath. A second exit animation
        // would fade it out and then blink it back in during restoration.
        if (Build.VERSION.SDK_INT >= 31) splashScreen.setOnExitAnimationListener { it.remove() }
        setContent {
            val view by work.frames.collectAsStateWithLifecycle()
            val preferences by work.preferences.collectAsStateWithLifecycle()
            WorkTheme(preferences) { dark ->
                SideEffect {
                    val bar = if (dark) SystemBarStyle.dark(0) else SystemBarStyle.light(0, 0)
                    enableEdgeToEdge(statusBarStyle = bar, navigationBarStyle = bar)
                }
                CompositionLocalProvider(LocalWork provides work, LocalPreferences provides preferences) {
                    WorkRoot(view)
                    work.exports.saved?.let { saved ->
                        val message = if (saved) s("Copy saved") else s("Couldn’t save a copy")
                        LaunchedEffect(saved) {
                            Toast.makeText(applicationContext, message, Toast.LENGTH_SHORT).show()
                            work.exports.dismiss()
                        }
                    }
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        work.foreground(true)
    }

    override fun onStop() {
        if (!isChangingConfigurations) work.foreground(false)
        super.onStop()
    }
}
