package org.krunk.browser

import android.annotation.SuppressLint
import android.content.ContentResolver
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.net.Uri
import android.os.Bundle
import android.util.Log
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.runtime.CompositionLocalProvider
import androidx.core.content.IntentCompat
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.launch
import org.krunk.browser.downloads.DownloadIntents
import org.krunk.browser.diag.LifeTrace
import org.krunk.browser.engine.ErrorPage
import org.krunk.browser.engine.ErrorPageAction
import org.krunk.browser.engine.LoadPolicy
import org.krunk.browser.engine.LoadSource
import org.krunk.browser.notify.SiteNotifications
import org.krunk.browser.ui.BrowserViewModel
import org.krunk.browser.ui.KrunkRoot
import org.krunk.browser.ui.Screen
import org.krunk.browser.ui.settings.VpnImportSniff
import org.krunk.browser.ui.settings.importVpnUri
import org.krunk.browser.ui.tv.LocalIsTv
import org.krunk.browser.ui.tv.TvKeys
import org.krunk.browser.ui.tv.isTv
import org.krunk.browser.vpn.ImportResult
import org.krunk.ffi.searchUrl

class MainActivity : ComponentActivity() {
    private val vm: BrowserViewModel by viewModels()
    private val app get() = application as KrunkApp

    // Android's own permission dialog, for a site that was allowed camera, location, ... (0.4.0).
    private val sitePermissionDialog =
        registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
            app.sitePermissions.android.onResult()
        }

    /** Android TV / Google TV (0.12.0): landscape only, keys from a remote (TvKeys). */
    private val tv by lazy { isTv() }

    override fun onCreate(savedInstanceState: Bundle?) = LifeTrace.timed("activity onCreate") {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        if (tv) requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        // Saved instance state means Android is bringing the task back (it killed the process in
        // the background): the tabs return whatever the start-up setting is.
        app.tabs.start(restoredBySystem = savedInstanceState != null)
        app.downloads.start(app.tabs)
        app.sitePermissions.android.attach(this, sitePermissionDialog::launch, ::shouldShowRequestPermissionRationale)
        handleIntent(intent, fresh = savedInstanceState == null)
        setContent { CompositionLocalProvider(LocalIsTv provides tv) { KrunkRoot(vm) } }
        // A TV has no touch mode: the remote's focus shows from the start. (A device that also
        // has a touch screen starts in touch mode, where nothing in Compose takes the focus.)
        if (tv) window.decorView.post { findViewById<android.view.View>(android.R.id.content)?.requestFocusFromTouch() }
        // "Open VPN settings" on the VPN error page (0.10.0). Set for this activity, cleared in
        // onDestroy so a finished activity is never kept alive by the hook.
        val onErrorAction: (ErrorPageAction) -> Unit = { action ->
            if (action == ErrorPageAction.OpenVpnSettings) vm.openVpnSettings()
        }
        errorAction = onErrorAction
        ErrorPage.onAction = onErrorAction
    }

    // On TV the browser screen sees the remote's keys before the views do: they scroll the page,
    // move its focus, drive the cursor or bring the toolbar back (ui/tv/TvKeys.kt).
    // RestrictedApi: androidx.core's ComponentActivity marks its own override of this platform
    // Activity method; overriding and calling up is what the platform API is for.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (tv && TvKeys.handler?.invoke(event) == true) return true
        return super.dispatchKeyEvent(event)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent, fresh = true)
    }

    private fun handleIntent(intent: Intent?, fresh: Boolean) {
        intent ?: return
        if (!fresh) return
        // Reopened from Recents: the system hands back the intent that started the task long
        // ago. Its link was opened then; opening it again would add a tab on every return.
        if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        // A tap on a download notification: Krunk's downloads screen.
        if (intent.action == DownloadIntents.ACTION_SHOW) {
            vm.push(Screen.Downloads)
            intent.action = null
            return
        }
        if (intent.action == SiteNotifications.ACTION_TAP) {
            app.siteNotificationTapped(
                intent.getIntExtra(SiteNotifications.EXTRA_ID, -1),
                intent.getStringExtra(SiteNotifications.EXTRA_TOKEN),
                intent.getStringExtra(SiteNotifications.EXTRA_ORIGIN),
            )
            vm.showBrowser()
            intent.action = null
            return
        }
        // A VPN profile file opened with or shared to Krunk (0.10.0): the VPN screen asks about it.
        vpnProfileUri(intent)?.let { uri ->
            lifecycleScope.launch { vm.offerVpnImport(importVpnUri(this@MainActivity, app.vpn, uri)) }
            intent.action = null
            return
        }
        // What another app sends is never trusted: only web addresses are opened, and they are
        // loaded as external links (LoadPolicy). Addresses are not written to the log.
        val url = when (intent.action) {
            Intent.ACTION_VIEW -> LoadPolicy.fromViewIntent(intent.dataString).also {
                if (it == null) Log.w(KrunkApp.TAG, "ignored a VIEW intent that is not a web address")
            }

            Intent.ACTION_SEND -> intent.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() }?.let { text ->
                // A VPN profile shared as text goes to the VPN screen if the core agrees it is one.
                val kind = VpnImportSniff.kind(text)
                if (kind != null) {
                    lifecycleScope.launch {
                        val result = app.vpn.importFile(VpnImportSniff.fileName(kind), text.toByteArray(Charsets.UTF_8))
                        if (result is ImportResult.Ok) vm.offerVpnImport(result) else openShared(sharedTextUrl(text))
                    }
                    null
                } else {
                    sharedTextUrl(text)
                }
            }

            else -> null
        }
        openShared(url)
        // Consume so a rotation does not reopen it.
        intent.action = null
    }

    /** A shared link opens; any other text is searched for (never loaded as an address). */
    private fun sharedTextUrl(text: String): String =
        LoadPolicy.urlInSharedText(text) ?: searchUrl(LoadPolicy.searchText(text), app.core.settings.searchTemplate)

    private fun openShared(url: String?) {
        if (url != null && app.tabs.openUntrusted(url, LoadSource.EXTERNAL_APP, activate = true, live = true) != null) {
            vm.showBrowser()
        }
    }

    /**
     * The profile file of a VIEW or SEND intent with a VPN profile type (the manifest's
     * filters), or a `content:` file named `.conf` / `.ovpn`. Only `content:` addresses: other
     * apps' `file:` paths are not readable without storage permission.
     */
    private fun vpnProfileUri(intent: Intent): Uri? {
        val uri = when (intent.action) {
            Intent.ACTION_VIEW -> intent.data
            Intent.ACTION_SEND -> IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
            else -> null
        } ?: return null
        if (uri.scheme != ContentResolver.SCHEME_CONTENT) return null
        val type = intent.type ?: contentResolver.getType(uri)
        val named = uri.lastPathSegment.orEmpty().lowercase().let { it.endsWith(".conf") || it.endsWith(".ovpn") }
        // A text file shared as a file (not as text) means nothing else to a browser: the core decides.
        val sharedText = intent.action == Intent.ACTION_SEND && type?.startsWith("text/") == true
        return uri.takeIf { type in VPN_TYPES || named || sharedText }
    }

    private companion object {
        val VPN_TYPES = setOf(
            "application/x-openvpn-profile",
            "application/x-wireguard-profile",
            "application/octet-stream",
        )
    }

    private var errorAction: ((ErrorPageAction) -> Unit)? = null

    override fun onDestroy() {
        if (ErrorPage.onAction === errorAction) ErrorPage.onAction = null
        // Not finishing: the system recreates the activity, and Android hands the result of a
        // permission dialog that is still open to the new one (AndroidPermissionGate).
        app.sitePermissions.android.detach(this, finishing = isFinishing && !isChangingConfigurations)
        super.onDestroy()
    }

    override fun onResume() = LifeTrace.timed("activity onResume") {
        super.onResume()
        app.sitePermissions.android.resumed(this)
    }

    override fun onPause() = LifeTrace.timed("activity onPause") {
        super.onPause()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // The activity handles rotation itself (configChanges). GeckoView 160 follows the display
        // on its own (GeckoRuntime registers a display listener that updates its orientation
        // after a short delay); telling it here as well costs nothing and is immediate, so
        // `screen.orientation` is right as soon as a page's orientation lock took effect.
        app.engine.runtime.orientationChanged()
    }

    override fun onStart() = LifeTrace.timed("activity onStart") {
        super.onStart()
        app.tabs.markRunning()
    }

    override fun onStop() = LifeTrace.timed("activity onStop") {
        super.onStop()
        // Going to the background (or being finished) is a clean exit as far as crash
        // detection is concerned; the session is saved here too.
        app.tabs.markCleanExit()
    }
}
