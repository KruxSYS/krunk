package org.krunk.browser

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.util.Base64
import android.util.Log
import androidx.core.content.ContextCompat
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.krunk.browser.core.KrunkCore
import org.krunk.browser.engine.GeckoEngine
import org.krunk.browser.engine.blocker.AllowList
import org.krunk.browser.engine.blocker.BlockerController
import org.krunk.browser.vault.KeystoreKeyWrapper
import org.krunk.browser.vault.VaultFiles

/**
 * Debug builds only (this file is in the `debug` source set): commands for the device checks,
 * sent with `adb shell am broadcast -a org.krunk.browser.DEBUG --es cmd <name> ...`, answered in
 * the log under the tag `KrunkGuard`. Used by `.pipeline/evidence-android-0.2.0/bin/a3.sh`.
 *
 *   status                         the blocker's state, the allow list, the last update
 *   allow | unallow --es host H    change Krunk's allow list and send it to the blocker
 *   update                         "Update filter lists"
 *   lists                          the blocker's selected lists
 *   setting --es name adblock|auto|strip --es value on|off
 *   blocker --es channel C --es msg JSON     one message to the blocker (e.g. to force its
 *                                  auto-update on for the gate test)
 *   guard-disable                  disable the guard extension (the "guard lost" test)
 *   downloads                      the downloads list (newest 20: id, state, bytes, name, reason,
 *                                  private, path), what runs and the part files
 *   downloads-time-limit           as if Android's six-hour limit for the service was reached
 *   recreate-session               throw the active tab's engine session away and give the tab a
 *                                  new one, as after a discard or a crash of the page's process
 */
object DebugHooks {
    private const val ACTION = "org.krunk.browser.DEBUG"
    private const val MAX_REPLY = 1500
    private val scope = MainScope()

    /** 0.4.0 M8 diagnosis: which ingredient of a download request the engine refuses. */
    private fun fetchTest(engine: GeckoEngine, url: String) {
        val variants = listOf<Pair<String, (org.mozilla.geckoview.WebRequest.Builder) -> Unit>>(
            "plain" to { _ -> },
            "get" to { b -> b.method("GET") },
            "range" to { b -> b.header("Range", "bytes=100-") },
            "if-range" to { b -> b.header("Range", "bytes=100-").header("If-Range", "\"a5-1-3000000\"") },
            "accept-enc" to { b -> b.header("Accept-Encoding", "identity") },
            "referrer" to { b -> b.referrer(url) },
        )
        for ((flagName, flags) in listOf(
            "none" to 0,
            "private" to org.mozilla.geckoview.GeckoWebExecutor.FETCH_FLAGS_PRIVATE,
        )) {
            for ((name, apply) in variants) {
                val b = org.mozilla.geckoview.WebRequest.Builder(url).header("X-Krunk-Fetch", "1")
                apply(b)
                org.mozilla.geckoview.GeckoWebExecutor(engine.runtime).fetch(b.build(), flags).accept(
                    { r ->
                        say("fetch-test $flagName/$name: status ${r?.statusCode}")
                        runCatching { r?.body?.close() }
                    },
                    { e -> say("fetch-test $flagName/$name: ${e?.javaClass?.simpleName} ${e?.message}") },
                )
            }
        }
    }

    /** Main-thread diagnostics (StrictMode log, stall watch, lifecycle timings: 0.16.2). */
    @Suppress("UNUSED_PARAMETER")
    fun onAppCreate(context: Context) = org.krunk.browser.diag.Diagnostics.start()

    fun install(context: Context, engine: GeckoEngine, core: KrunkCore) {
        ContextCompat.registerReceiver(
            context,
            object : BroadcastReceiver() {
                override fun onReceive(c: Context, intent: Intent) {
                    val cmd = intent.getStringExtra("cmd")
                    if (cmd == "recreate-session") {
                        recreateSession(c.applicationContext as KrunkApp)
                    } else if (cmd == "downloads") {
                        val app = c.applicationContext as KrunkApp
                        scope.launch { app.downloads.describe().chunked(MAX_REPLY).forEach(::say) }
                    } else if (cmd != null && cmd.startsWith("fetch-test ")) {
                        fetchTest(engine, cmd.removePrefix("fetch-test "))
                    } else if (cmd == "downloads-time-limit") {
                        (c.applicationContext as KrunkApp).downloads.serviceTimeLimit()
                        say("downloads-time-limit: sent")
                    } else if (cmd != null && cmd.startsWith("vault-")) {
                        vault(cmd, c.applicationContext as KrunkApp)
                    } else {
                        run(intent, engine, core)
                    }
                }
            },
            IntentFilter(ACTION),
            ContextCompat.RECEIVER_EXPORTED,
        )
    }

    /**
     * The vault (0.3.0):
     *   vault-status     its state
     *   vault-drop-key   deletes the Keystore key that wraps the vault key (the "key lost" case)
     *   vault-fixture    writes files/krunk-vault/vault-inner.json: the vault file with only the
     *                    Keystore layer of `vaultKey` removed (still sealed by the password), for
     *                    the cross-platform format test
     */
    private fun vault(cmd: String, app: KrunkApp) {
        when (cmd) {
            "vault-status" -> say(
                "vault state=${app.vault.state.value} grace=${app.vaultLock.currentGraceSeconds} minutes=${app.vaultLock.current}",
            )

            "vault-drop-key" -> {
                KeystoreKeyWrapper.onDevice().deleteKey()
                app.vault.refresh()
                say("vault key deleted, state=${app.vault.state.value}")
            }

            "vault-fixture" -> try {
                val file = VaultFiles.vaultFile(app.filesDir)
                val text = file.readText()
                val wrapped = Regex("\"vaultKey\"\\s*:\\s*\"([^\"]+)\"").find(text)?.groupValues?.get(1)
                    ?: error("no vaultKey")
                val inner = KeystoreKeyWrapper.onDevice().unprotect(Base64.decode(wrapped, Base64.DEFAULT))
                val out = text
                    .replace(wrapped, Base64.encodeToString(inner, Base64.NO_WRAP))
                    .replace("\"wrap\":\"android-keystore\"", "\"wrap\":\"none\"")
                    .replace("\"wrap\": \"android-keystore\"", "\"wrap\": \"none\"")
                java.io.File(file.parentFile, "vault-inner.json").writeText(out)
                say("vault fixture written (${out.length} chars, wrap none: ${out.contains("\"none\"")})")
            } catch (e: Exception) {
                say("vault fixture failed: ${e.javaClass.simpleName}")
            }

            else -> say("vault unknown command $cmd")
        }
    }

    private fun say(text: String) {
        Log.i(BlockerController.GUARD_TAG, "debug: $text")
    }

    /** The active tab gets a new session through the tab manager's own path (crash recovery). */
    private fun recreateSession(app: KrunkApp) {
        val tabs = app.tabs
        val id = tabs.activeId.value
        if (!tabs.started || id == null || !tabs.recreateSession(id)) {
            say("recreate-session: no active tab with a session")
            return
        }
        say("recreate-session: tab $id has a new session, desktop=${tabs.session(id)?.current?.desktopMode}")
    }

    private fun run(intent: Intent, engine: GeckoEngine, core: KrunkCore) {
        val blocker = engine.blocker
        val allow = AllowList(core.store)
        when (val cmd = intent.getStringExtra("cmd")) {
            "status" -> say(
                "status ${blocker.debugState()} allow=${allow.hosts()} " +
                    "updated=${runCatching { core.store.kvGet(AllowList.KV_LISTS_UPDATED) }.getOrNull()} " +
                    "adblock=${core.settings.current.adblockEnabled} auto=${core.settings.current.filterAutoUpdate} " +
                    "strip=${core.settings.current.stripTrackingParams}",
            )

            "allow", "unallow" -> {
                val host = intent.getStringExtra("host").orEmpty()
                val result = if (cmd == "allow") allow.allow(host) else allow.remove(host)
                blocker.allowListChanged { ok ->
                    say("$cmd $host -> $result, blocker took it: $ok, list ${allow.hosts()}")
                }
            }

            "update" -> {
                blocker.updateNow()
                say("update started: ${blocker.update.value}")
            }

            "lists" -> blocker.lists { say("lists ${it?.joinToString { l -> "${l.key}:${l.filters}:${l.written}" }}") }

            "setting" -> {
                val on = intent.getStringExtra("value") == "on"
                val name = intent.getStringExtra("name")
                scope.launch {
                    val r = core.settings.update { s ->
                        when (name) {
                            "adblock" -> s.copy(adblockEnabled = on)
                            "auto" -> s.copy(filterAutoUpdate = on)
                            "strip" -> s.copy(stripTrackingParams = on)
                            else -> s
                        }
                    }
                    if (r.isSuccess) engine.applySettings(core.settings.current)
                    say("setting $name=$on saved=${r.isSuccess}")
                }
            }

            "blocker" -> blocker.debugCall(
                intent.getStringExtra("channel") ?: "dashboard",
                JSONObject(intent.getStringExtra("msg") ?: "{}"),
            ) { ok, reply -> say("blocker reply ok=$ok ${reply.toString().take(MAX_REPLY)}") }

            "guard-disable" -> {
                blocker.debugDisableGuard()
                say("guard disable requested")
            }

            else -> say("unknown command $cmd")
        }
    }
}
