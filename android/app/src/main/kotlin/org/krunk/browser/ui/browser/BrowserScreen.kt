package org.krunk.browser.ui.browser

import android.os.SystemClock
import android.view.View
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.windowInsetsBottomHeight
import androidx.compose.foundation.layout.windowInsetsTopHeight
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.roundToInt
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.krunk.browser.R
import org.krunk.browser.engine.ContextTarget
import org.krunk.browser.engine.ExternalLink
import org.krunk.browser.engine.KrunkSelectionDelegate
import org.krunk.browser.engine.KrunkSession
import org.krunk.browser.engine.LoadSource
import org.krunk.browser.engine.NestedGeckoView
import org.krunk.browser.engine.backAction
import org.krunk.browser.engine.originOf
import org.krunk.browser.tabs.LinkOpen
import org.krunk.browser.tabs.TabEvent
import org.krunk.browser.ui.BrowserViewModel
import org.krunk.browser.ui.LocalScreenOnTop
import org.krunk.browser.ui.Screen
import org.krunk.browser.ui.newtab.NewTabScreen
import org.krunk.browser.ui.tabs.RestoreTabsPrompt
import org.krunk.browser.ui.theme.LocalKrunkDark
import org.krunk.browser.ui.theme.LocalKrunkStyle
import org.krunk.browser.ui.tv.LocalIsTv
import org.krunk.browser.ui.tv.TvBrowserState
import org.krunk.browser.ui.tv.TvCursorOverlay
import org.krunk.browser.ui.tv.TvMode
import org.krunk.browser.ui.tv.TvPageKeys
import org.krunk.browser.ui.tv.TvSafeArea
import org.krunk.browser.ui.tv.TvToolbarMargins
import org.krunk.browser.update.UpdateChannel
import org.krunk.ffi.ToolbarPosition
import org.krunk.ffi.cleanLink

/**
 * The browser: the page (GeckoView, or the native new-tab page), the toolbar at the top (the
 * default) or the bottom (hides while scrolling down, via the page's nested scroll), the address editor with
 * suggestions, the find bar, the link long-press sheet, downloads, full screen, back order.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BrowserScreen(vm: BrowserViewModel) {
    val tab by vm.activeTab.collectAsStateWithLifecycle()
    val tabs by vm.tabs.tabs.collectAsStateWithLifecycle()
    val settings by vm.settings.collectAsStateWithLifecycle()
    val editing by vm.editing.collectAsStateWithLifecycle()
    val suggestions by vm.suggestions.collectAsStateWithLifecycle()
    val findActive by vm.findActive.collectAsStateWithLifecycle()
    val findText by vm.findText.collectAsStateWithLifecycle()
    val page = tab?.page
    val session = tab?.let { vm.tabs.session(it.id) }
    // False while another screen covers the browser, which stays composed under it so the page
    // view is not built again on return. Covered, it keeps still (see LocalScreenOnTop): no Back
    // handling, no system bars, the page view hidden, and every dialog or sheet waits. Anything
    // new here that opens a window has to wait the same way: `state?.takeIf { onTop }`.
    val onTop = LocalScreenOnTop.current
    val fullScreen = page?.fullScreen == true
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }
    val dark = LocalKrunkDark.current
    val toolbarScroll = rememberToolbarScrollState()
    // On TV (0.12.0) the toolbar is always at the top, below the overscan margin, and the remote
    // moves between it and the page (ui/tv).
    val tv = LocalIsTv.current
    val top = settings.toolbarPosition == ToolbarPosition.TOP || tv
    val chromeHeight = if (tv) ToolbarHeight + TvSafeArea.calculateTopPadding() else ToolbarHeight
    val toolbarHeightPx = with(LocalDensity.current) { chromeHeight.toPx() }
    val tvState = remember { TvBrowserState() }
    val addressFocus = remember { FocusRequester() }
    var geckoView by remember { mutableStateOf<NestedGeckoView?>(null) }
    var contextTarget by remember { mutableStateOf<Pair<UInt, ContextTarget>?>(null) }
    var refreshing by remember { mutableStateOf(false) }
    var external by remember { mutableStateOf<ExternalLink?>(null) }

    // The strip behind the status bar (toolbar at the top) or behind the navigation bar (toolbar
    // at the bottom) is filled like the toolbar: a dark gradient there needs light system icons
    // even in the light theme.
    val style = LocalKrunkStyle.current
    if (onTop) {
        SystemBarsEffect(
            fullScreen = fullScreen,
            darkTheme = dark,
            darkStatusBar = if (top) style.stripDark else dark,
            darkNavigationBar = if (top) dark else style.stripDark,
        )
    }

    // Back, in order (see decideBack): find bar, address editing, full screen, page history, the
    // tab it was opened from, the app it was opened for; else a second Back within two seconds
    // puts Krunk in the background (the tabs stay, the activity is not finished).
    var exitArmedAt by remember { mutableStateOf<Long?>(null) }
    val exitHint = stringResource(R.string.back_exit_hint)
    BackHandler(enabled = onTop) {
        val current = tab
        val opener = current?.backOpener?.takeIf { o -> tabs.any { it.id == o } }
        val now = SystemClock.elapsedRealtime()
        val decision = decideBack(
            BackInput(
                findActive = findActive,
                editing = editing,
                fullScreen = fullScreen,
                backAction = backAction(page),
                backOpenerAlive = opener != null,
                fromApp = current?.fromApp == true,
                exitArmedAtMs = exitArmedAt,
                nowMs = now,
            ),
        )
        if (tv && tvState.mode != TvMode.CHROME && decision == BackDecision.ArmExit) {
            // TV: nothing to go back to on the page; the remote goes to the toolbar first.
            tvState.mode = TvMode.CHROME
            toolbarScroll.show()
            runCatching { addressFocus.requestFocus() }
            return@BackHandler
        }
        if (decision != BackDecision.ArmExit) exitArmedAt = null
        when (decision) {
            BackDecision.CloseFind -> vm.closeFind()

            BackDecision.StopEditing -> vm.stopEditing()

            BackDecision.LeaveFullScreen -> session?.leaveFullScreen()

            BackDecision.PageBack -> vm.tabs.back()

            BackDecision.CloseToOpener ->
                if (current != null && opener != null) vm.tabs.closeToOpener(current.id, opener)

            BackDecision.CloseAndBackground -> {
                current?.let { vm.tabs.close(it.id) }
                context.findActivity()?.moveTaskToBack(true)
            }

            BackDecision.Exit -> context.findActivity()?.moveTaskToBack(true)

            BackDecision.ArmExit -> {
                exitArmedAt = now
                Toast.makeText(context, exitHint, Toast.LENGTH_SHORT).show()
            }
        }
    }

    val crashed = page?.crashed == true
    val blockedUrl = page?.blocked
    val certError = page?.loadError?.cert
    val toolbarMayHide = !editing && !findActive && !fullScreen && tab?.isNewTab == false && !crashed &&
        blockedUrl == null && certError == null
    SideEffect {
        toolbarScroll.heightPx = toolbarHeightPx
        toolbarScroll.enabled = toolbarMayHide
    }
    // The toolbar comes back whenever the page under it is about to be another one: a load
    // starts or ends, the site changes. A hidden address bar must not outlive a navigation, and
    // on a page that cannot scroll nothing else would bring it back.
    val loading = page?.loading == true
    val site = originOf(tab?.url ?: "")
    LaunchedEffect(tab?.id, editing, findActive, tab?.isNewTab, crashed, loading, site) { toolbarScroll.show() }
    // The find bar belongs to the tab it was opened on.
    LaunchedEffect(tab?.id) { vm.closeFind() }
    // Pull-to-refresh ends with the reload. It follows the session's own state, because a reload
    // can start and finish within one frame (an error page), which composition would never see.
    LaunchedEffect(refreshing, session) {
        if (!refreshing) return@LaunchedEffect
        if (session != null) {
            withTimeoutOrNull(REFRESH_START_MS) { session.state.first { it.loading } }
            withTimeoutOrNull(REFRESH_MAX_MS) { session.state.first { !it.loading } }
        }
        refreshing = false
    }
    // Gecko is told how far the toolbar has slid away (0 = fully shown, -height = hidden), so
    // it keeps bottom-fixed page elements inside what is really visible. Collected outside of
    // composition: the screen is not recomposed for every scrolled pixel.
    LaunchedEffect(geckoView, fullScreen) {
        val view = geckoView ?: return@LaunchedEffect
        snapshotFlow { toolbarScroll.offsetPx }.collect { hidden ->
            view.setVerticalClipping(if (fullScreen) 0 else -hidden.roundToInt())
        }
    }

    val pageUnavailable = stringResource(R.string.page_unavailable)
    val noAppForLink = stringResource(R.string.external_no_app)

    // The database could not be opened: say once that this session keeps nothing.
    val storageFailed = stringResource(R.string.storage_failed)
    LaunchedEffect(Unit) {
        if (vm.core.storageError != null) snackbar.showSnackbar(storageFailed, duration = SnackbarDuration.Long)
    }

    // Messages are shown from their own coroutine: the collector below must not wait the
    // seconds a snackbar stays, or the next event (a link menu) would be late.
    fun toast(msg: String) = scope.launch { snackbar.showSnackbar(msg) }
    LaunchedEffect(Unit) {
        vm.tabs.events.collect { ev ->
            when (ev) {
                is TabEvent.ContextMenu -> {
                    val private = vm.tabs.tabs.value.firstOrNull { it.id == ev.tabId }?.private == true
                    if (contextActions(ev.target, private).isNotEmpty()) contextTarget = ev.tabId to ev.target
                }

                // A mail or phone link: straight to Android when the user tapped it, else asked
                // first. One question at a time.
                is TabEvent.External -> when {
                    ev.ask -> if (external == null) external = ev.link
                    !ExternalOpen.launch(context, ev.link) -> toast(noAppForLink)
                }

                // A krunk:// page the Windows browser has and Android does not: say so.
                is TabEvent.OpenScreen -> Screen.forPage(ev.page)?.let { vm.push(it) } ?: toast(pageUnavailable)
            }
        }
    }

    val chromeVisible = !fullScreen

    // TV: the remote's keys on the page, and a focused element whenever the browser is on top
    // (at launch, after another screen or the address editor closed).
    if (tv) {
        val webPage = session != null && tab?.isNewTab == false && blockedUrl == null && certError == null && !crashed
        TvPageKeys(
            state = tvState,
            view = geckoView.takeIf { webPage },
            session = session?.gecko,
            active = onTop && !editing && !findActive && !fullScreen && webPage,
            toChrome = {
                toolbarScroll.show()
                runCatching { addressFocus.requestFocus() }
            },
        )
        val inputMode = LocalInputModeManager.current.inputMode
        LaunchedEffect(onTop, editing, tab?.id, inputMode) {
            if (!onTop || editing) return@LaunchedEffect
            withFrameNanos { }
            val view = geckoView
            if (tvState.mode != TvMode.CHROME && view != null && webPage) {
                view.requestFocus()
            } else {
                tvState.mode = TvMode.CHROME
                runCatching { addressFocus.requestFocus() }
            }
        }
    }

    Box(Modifier.fillMaxSize()) {
        // With the toolbar at the top the status bar strip takes the toolbar's colour, so the two
        // read as one header (also while the toolbar slides away under it).
        if (top && chromeVisible) {
            Spacer(
                Modifier
                    .fillMaxWidth()
                    .windowInsetsTopHeight(WindowInsets.safeDrawing)
                    .background(style.toolbar),
            )
        }
        // With the toolbar at the bottom the same goes for the area behind the navigation bar.
        if (!top && chromeVisible) {
            Spacer(
                Modifier
                    .align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .windowInsetsBottomHeight(WindowInsets.navigationBars)
                    .background(style.toolbar),
            )
        }
        // Everything stays inside the safe area: the page is moved down by the visible toolbar and
        // the toolbar slides out of view, and neither may draw under the system bars.
        Box(Modifier.fillMaxSize().then(if (fullScreen) Modifier else Modifier.safeDrawingPadding().clipToBounds())) {
            // ----- page -----
            if (tab?.isNewTab == true || session == null) {
                NewTabScreen(
                    vm,
                    Modifier
                        .fillMaxSize()
                        .padding(top = if (top) chromeHeight else 0.dp, bottom = if (!top) chromeHeight else 0.dp),
                )
            } else if (blockedUrl != null) {
                PageBlocked(
                    url = blockedUrl,
                    onBack = { vm.tabs.leaveBlocked() },
                    onOpenOnce = { vm.tabs.openBlockedOnce() },
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(top = if (top) chromeHeight else 0.dp, bottom = if (!top) chromeHeight else 0.dp),
                )
            } else if (certError != null) {
                PageCertError(
                    error = certError,
                    onBack = { vm.tabs.leaveCertError() },
                    onContinue = { keep, onDone -> vm.tabs.continuePastCertError(remember = keep, onDone = onDone) },
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(top = if (top) chromeHeight else 0.dp, bottom = if (!top) chromeHeight else 0.dp),
                )
            } else if (crashed) {
                PageCrashed(
                    onReload = { vm.tabs.reload() },
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(top = if (top) chromeHeight else 0.dp, bottom = if (!top) chromeHeight else 0.dp),
                )
            } else {
                PullToRefreshBox(
                    isRefreshing = refreshing,
                    onRefresh = {
                        refreshing = true
                        vm.tabs.reload()
                    },
                    modifier = Modifier
                        .fillMaxSize()
                        .nestedScroll(toolbarScroll)
                        // Read in the layer, not in composition: no recomposition per scrolled pixel.
                        .graphicsLayer {
                            translationY = if (top && chromeVisible) toolbarHeightPx - toolbarScroll.offsetPx else 0f
                        },
                ) {
                    PageView(
                        session = session,
                        fullScreen = fullScreen,
                        visible = onTop,
                        toolbarMaxPx = toolbarHeightPx,
                        onView = { geckoView = it },
                    )
                    if (tv) TvCursorOverlay(tvState)
                    // The menu over selected text gets Krunk's entries (search, open address).
                    // It needs the activity, so it is set while the page is on screen.
                    val openLabel = stringResource(R.string.selection_open)
                    DisposableEffect(session, context) {
                        val activity = context.findActivity()
                        if (activity != null) {
                            session.gecko.selectionActionDelegate = KrunkSelectionDelegate(
                                activity,
                                entries = { text ->
                                    SelectionActions.of(
                                        text,
                                        vm.settingsRepo.searchName,
                                        vm.settingsRepo.searchTemplate,
                                    ) {
                                        openLabel.format(it)
                                    }
                                },
                                open = { action ->
                                    val private = session.private
                                    when (action) {
                                        // Krunk's own search address.
                                        is SelectionAction.Search ->
                                            vm.tabs.openTab(action.url, private = private, opener = session.id)

                                        // Text from the page: a web address only, loaded on its behalf.
                                        is SelectionAction.Open -> vm.tabs.openUntrusted(
                                            action.url,
                                            LoadSource.PAGE,
                                            private = private,
                                            activate = true,
                                            opener = session.id,
                                        )
                                    }
                                },
                            )
                        }
                        onDispose { session.gecko.selectionActionDelegate = null }
                    }
                }
            }

            // ----- chrome -----
            if (chromeVisible) {
                val align = if (top) Alignment.TopCenter else Alignment.BottomCenter
                Column(
                    Modifier
                        .align(align)
                        .fillMaxWidth()
                        .graphicsLayer {
                            translationY = if (top) -toolbarScroll.offsetPx else toolbarScroll.offsetPx
                        }
                        .then(
                            if (tv) {
                                Modifier
                                    .background(style.toolbar)
                                    .padding(TvToolbarMargins)
                                    // Down from the toolbar: into the page (the new tab page is
                                    // Compose and is reached by the normal focus search).
                                    .onPreviewKeyEvent { ev ->
                                        val view = geckoView
                                        if (ev.type == KeyEventType.KeyDown && ev.key == Key.DirectionDown &&
                                            view != null && tab?.isNewTab == false && !editing
                                        ) {
                                            view.requestFocus()
                                            tvState.mode = TvMode.PAGE
                                            true
                                        } else {
                                            false
                                        }
                                    }
                            } else {
                                Modifier
                            },
                        ),
                ) {
                    if (!top && page != null && page.loading) ProgressLine(page.progress)
                    when {
                        findActive -> FindBar(
                            text = findText,
                            current = page?.findCurrent ?: 0,
                            total = page?.findTotal ?: 0,
                            onText = vm::findTyped,
                            onPrevious = { vm.findNext(forward = false) },
                            onNext = { vm.findNext(forward = true) },
                            onClose = vm::closeFind,
                        )

                        else -> BrowserToolbar(
                            vm = vm,
                            tab = tab,
                            tabCount = tabs.size,
                            onOpenTabs = {
                                val view = geckoView
                                if (view != null && tab?.isNewTab == false) {
                                    vm.tabs.captureThumbnail(view) { vm.push(Screen.TabSwitcher) }
                                } else {
                                    vm.push(Screen.TabSwitcher)
                                }
                            },
                            onMessage = { msg -> scope.launch { snackbar.showSnackbar(msg) } },
                            addressFocus = addressFocus.takeIf { tv },
                            onCursorMode = if (tv && session != null && tab?.isNewTab == false) {
                                {
                                    geckoView?.let { view ->
                                        view.requestFocus()
                                        tvState.showCursor(view)
                                    }
                                }
                            } else {
                                null
                            },
                        )
                    }
                    if (top && page != null && page.loading) ProgressLine(page.progress)
                }
            }

            // ----- address editing: editor at the top, suggestions below, over everything -----
            if (editing) {
                val placeholder = stringResource(R.string.address_placeholder, vm.settingsRepo.searchName)
                Column(Modifier.fillMaxSize()) {
                    Box(
                        // Its own background: without one the page (or the toolbar) shows around the field.
                        Modifier
                            .fillMaxWidth()
                            .background(style.toolbar)
                            .then(if (tv) Modifier.padding(TvToolbarMargins) else Modifier)
                            .height(ToolbarHeight)
                            .padding(horizontal = 8.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        AddressEditor(vm, placeholder, Modifier.fillMaxWidth())
                    }
                    SuggestionsPanel(
                        suggestions = suggestions,
                        onPick = { row -> vm.goTo(row.url) },
                        onFill = { row -> vm.fillTyped(row.fill.ifEmpty { row.url }) },
                        onDismiss = { vm.stopEditing() },
                        modifier = Modifier.fillMaxSize(),
                    )
                }
            }

            SnackbarHost(
                snackbar,
                Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = if (!top && chromeVisible) chromeHeight else 0.dp),
            )
            // A new version the automatic update check found (website build only).
            if (onTop) {
                UpdateChannel.Notice(
                    onOpen = { vm.push(Screen.About) },
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .padding(bottom = if (!top && chromeVisible) chromeHeight else 0.dp),
                )
            }
            if (onTop) RestoreTabsPrompt(vm)
        }
    }

    // What the page on screen asks (alert, confirm, prompt, a list, sign-in), one at a time.
    val pagePrompt by vm.tabs.prompt.collectAsStateWithLifecycle()
    pagePrompt?.takeIf { onTop }?.let { PagePromptDialog(it) }
    // Android refused a permission a site needed.
    // Collected only while the browser is on top: a message raised meanwhile waits in its
    // channel instead of timing out unseen under the covering screen.
    if (onTop) PermissionMessages(vm.engine.permissions, snackbar)

    external?.takeIf { onTop }?.let { link ->
        ExternalLinkDialog(
            link = link,
            onOpen = {
                external = null
                if (!ExternalOpen.launch(context, link)) toast(noAppForLink)
            },
            onCancel = { external = null },
        )
    }

    // A page can go full screen on any tap and then draw its own "browser": say which site it is
    // and how to get out, every time.
    val fullScreenHint = stringResource(R.string.fullscreen_hint)
    val fullScreenHintSite = stringResource(R.string.fullscreen_hint_site)
    LaunchedEffect(fullScreen) {
        if (fullScreen) {
            val site = pillText(tab?.url ?: "")
            snackbar.showSnackbar(if (site.isEmpty()) fullScreenHint else fullScreenHintSite.format(site))
        }
    }

    contextTarget?.takeIf { onTop }?.let { (tabId, target) ->
        val private = tab?.private == true
        val copied = stringResource(R.string.copied)
        val opened = stringResource(R.string.tab_opened_background)
        val shareTitle = stringResource(R.string.share_chooser)
        ContextMenuSheet(
            target = target,
            privateTab = private,
            onDismiss = { contextTarget = null },
            onAction = { action ->
                contextTarget = null
                val link = target.linkUri ?: ""
                val src = target.srcUri ?: ""
                when (action) {
                    // A page chose these addresses: web addresses only, loaded on its behalf.
                    ContextAction.OPEN_NEW_TAB -> {
                        val id = vm.tabs.openUntrusted(
                            link,
                            LoadSource.PAGE,
                            private = private,
                            activate = vm.tabs.linkTabInFront(LinkOpen.LINK_MENU),
                            opener = tabId,
                        )
                        if (id != null && !vm.tabs.linkTabInFront(LinkOpen.LINK_MENU)) toast(opened)
                    }

                    ContextAction.OPEN_PRIVATE_TAB -> vm.tabs.openUntrusted(
                        link,
                        LoadSource.PAGE,
                        private = true,
                        activate = true,
                        opener = tabId,
                    )

                    ContextAction.COPY_LINK -> if (!Share.copy(context, "URL", link, private)) toast(copied)

                    ContextAction.COPY_CLEAN_LINK -> if (!Share.copy(
                            context,
                            "URL",
                            cleanLink(link),
                            private,
                        )
                    ) {
                        toast(copied)
                    }

                    ContextAction.SHARE_LINK -> Share.text(context, link, target.copyableText, shareTitle)

                    ContextAction.COPY_LINK_TEXT -> if (!Share.copy(
                            context,
                            "Text",
                            target.copyableText ?: "",
                            private,
                        )
                    ) {
                        toast(copied)
                    }

                    // Fetched by the engine itself, as the tab would: its cookies, its referrer.
                    ContextAction.DOWNLOAD_LINK ->
                        vm.downloads.download(link, vm.tabs.session(tabId)?.current?.url, private)

                    ContextAction.OPEN_IMAGE_NEW_TAB -> {
                        val id = vm.tabs.openUntrusted(
                            src,
                            LoadSource.PAGE,
                            private = private,
                            activate = vm.tabs.linkTabInFront(LinkOpen.LINK_MENU),
                            opener = tabId,
                        )
                        if (id != null && !vm.tabs.linkTabInFront(LinkOpen.LINK_MENU)) toast(opened)
                    }

                    ContextAction.SAVE_IMAGE, ContextAction.SAVE_MEDIA ->
                        vm.downloads.download(src, vm.tabs.session(tabId)?.current?.url, private)

                    ContextAction.COPY_IMAGE_LINK -> if (!Share.copy(context, "URL", src, private)) toast(copied)
                }
            },
        )
    }
}

/**
 * Shown instead of the page when the blocker stopped the load: the address itself is on a filter
 * list. Nothing was requested from it. "Open once" lets it through for two minutes.
 */
@Composable
private fun PageBlocked(url: String, onBack: () -> Unit, onOpenOnce: () -> Unit, modifier: Modifier = Modifier) {
    Column(
        modifier.verticalScroll(rememberScrollState()).padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(stringResource(R.string.page_blocked_title), style = MaterialTheme.typography.titleLarge)
        Text(
            url.take(MAX_BLOCKED_URL),
            style = MaterialTheme.typography.bodyMedium,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 12.dp),
        )
        Text(
            stringResource(R.string.page_blocked_message),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 12.dp, bottom = 24.dp),
        )
        Button(onClick = onBack) { Text(stringResource(R.string.page_blocked_back)) }
        TextButton(onClick = onOpenOnce, modifier = Modifier.padding(top = 4.dp)) {
            Text(stringResource(R.string.page_blocked_open_once))
        }
    }
}

private const val MAX_BLOCKED_URL = 300

/** Shown instead of the page after its process crashed or was killed by the system. */
@Composable
private fun PageCrashed(onReload: () -> Unit, modifier: Modifier = Modifier) {
    Column(
        modifier.padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(stringResource(R.string.page_crashed_title), style = MaterialTheme.typography.titleLarge)
        Text(
            stringResource(R.string.page_crashed_message),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = 8.dp, bottom = 24.dp),
        )
        Button(onClick = onReload) { Text(stringResource(R.string.toolbar_reload)) }
    }
}

private const val REFRESH_START_MS = 1_500L
private const val REFRESH_MAX_MS = 20_000L

@Composable
private fun ProgressLine(progress: Float) {
    LinearProgressIndicator(progress = { progress }, modifier = Modifier.fillMaxWidth().height(3.dp))
}

/**
 * The GeckoView of the active session. Gecko lays the page out with [toolbarMaxPx] reserved for
 * the toolbar and shows the reserved strip as the toolbar slides away (the browser screen
 * reports how far with `setVerticalClipping`), so the page never jumps while the toolbar hides.
 *
 * Not [visible] while another screen covers the browser: the view and its session stay as they
 * are, but an invisible view has no surface (the engine stops drawing, as it does when the app
 * is in the background), cannot hold the focus or the keyboard, gets no keys or touches and is
 * not in the accessibility tree. The session itself stays active, as it did while the view was
 * taken apart for another screen.
 */
@Composable
private fun PageView(
    session: KrunkSession,
    fullScreen: Boolean,
    visible: Boolean,
    toolbarMaxPx: Float,
    onView: (NestedGeckoView?) -> Unit,
) {
    AndroidView(
        modifier = Modifier.fillMaxSize(),
        factory = { ctx ->
            NestedGeckoView(ctx).also { onView(it) }
        },
        update = { view ->
            if (view.session != session.gecko) {
                if (view.session != null) view.releaseSession()
                view.setSession(session.gecko)
            }
            val visibility = if (visible) View.VISIBLE else View.INVISIBLE
            if (view.visibility != visibility) view.visibility = visibility
            view.onTouchUp = session::touched
            view.nestedScrollAllowed = !fullScreen
            val max = if (fullScreen) 0 else toolbarMaxPx.toInt()
            view.setDynamicToolbarMaxHeight(max)
        },
        onRelease = { view ->
            onView(null)
            view.releaseSession()
        },
    )
}

/** The activity a context belongs to (a Compose context is usually a wrapper around it). */
private fun android.content.Context.findActivity(): android.app.Activity? {
    var c: android.content.Context? = this
    while (c is android.content.ContextWrapper) {
        if (c is android.app.Activity) return c
        c = c.baseContext
    }
    return null
}
