package org.krunk.browser.update

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

/**
 * The Play build: Google Play updates the app, so there is no update check (neither the button
 * nor the automatic one), no update screen, no notice, no request to Krunk's server and no
 * installer (and no REQUEST_INSTALL_PACKAGES permission). The direct flavour's version of this
 * object has the website APK's update check.
 */
object UpdateChannel {
    const val AVAILABLE = false

    @Suppress("UNUSED_PARAMETER")
    fun onAppStart(context: Context) = Unit

    @Suppress("UNUSED_PARAMETER")
    fun onForeground(context: Context, enabled: () -> Boolean) = Unit

    @Suppress("UNUSED_PARAMETER")
    @Composable
    fun AboutSection(autoCheck: Boolean, onAutoCheck: (Boolean) -> Unit) = Unit

    @Suppress("UNUSED_PARAMETER")
    @Composable
    fun Notice(onOpen: () -> Unit, modifier: Modifier = Modifier) = Unit
}
