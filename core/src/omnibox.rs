//! Address-bar suggestions (Krunk 0.5.1): what to offer while the user types. The first row
//! is what Enter would do anyway (search the words, or go to the typed address), then the
//! bookmarks and history pages whose title or address matches, most visited first, without
//! duplicates. Since 0.10.2 a typed site name brings up the site itself (`youtube.com` for
//! "yo") with its most visited pages under it, and that row is completed inline and listed
//! first (see [`query`]). Pure logic over the store; the shell and the popup only display and
//! pick.

use crate::protocol::{AddressMode, AddressSuggestion, AddressSuggestionKind, InlineCompletion};
use crate::storage::Store;
use crate::urlclean;

/// Rows per dropdown (the first is the search/address row).
pub const MAX_ROWS: usize = 7;
/// Height of one row and the list's padding, in CSS px of the popup (`popup.css`).
pub const ROW_CSS: f64 = 38.0;
pub const PAD_CSS: f64 = 8.0;

/// The popup height for `rows` rows.
pub fn height_css(rows: usize) -> f64 {
    PAD_CSS + ROW_CSS * rows.max(1) as f64
}

/// Pages of the typed site listed under it.
const SITE_PAGES: usize = 3;

/// The rows and the inline completion for `text`, as the address bar shows them: a completed
/// row moves to the top (it is what Enter does), the search/address row comes next.
pub fn query(store: &Store, text: &str, search_template: &str) -> (Vec<AddressSuggestion>, Option<InlineCompletion>) {
    let picked = store.input_history_matches(text, 2).unwrap_or_default();
    let mut entries = suggestions_with(store, text, search_template, &picked);
    // 0.35.0: what the user picked before for this text completes first, also a deeper page.
    let mut inline = picked
        .first()
        .and_then(|(url, _)| adaptive_completion(url, text, &entries))
        .or_else(|| inline_completion(text, &entries));
    if let Some(i) = inline.as_mut().filter(|i| i.index > 0) {
        let row = entries.remove(i.index);
        entries.insert(0, row);
        i.index = 0;
    }
    (entries, inline)
}

// ---------------------------------------------------------------- tabs and modes (0.35.0)

/// An open tab the host offers to the address bar ("Switch to tab").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTab {
    pub id: u32,
    pub url: String,
    pub title: String,
    pub private: bool,
}

/// What the host knows besides the store (Windows 0.35.0; Android uses [`query`]).
#[derive(Debug, Clone, Default)]
pub struct QueryCtx<'a> {
    /// Every open tab of the window's kind and of the others (filtered here by `private`).
    pub open_tabs: &'a [OpenTab],
    /// The tab the address bar belongs to (never offered to itself).
    pub current_tab: Option<u32>,
    /// The window is private: only private tabs, no synced tabs.
    pub private: bool,
    /// The mode chip the shell set, if any.
    pub mode: Option<AddressMode>,
    /// `@tabs ` / `@bookmarks ` / `@history ` typed at the start set a mode too.
    pub parse_modes: bool,
}

/// Open-tab and synced-tab rows added to an ordinary query (each at most).
pub const MAX_TAB_ROWS: usize = 2;

/// The mode a typed prefix asks for, and the text after it: `@tabs news` → (Tabs, "news").
/// Only the whole word followed by a space (or the end) counts.
pub fn parse_mode(text: &str) -> (Option<AddressMode>, &str) {
    let t = text.trim_start();
    for (word, mode) in
        [("@tabs", AddressMode::Tabs), ("@bookmarks", AddressMode::Bookmarks), ("@history", AddressMode::History)]
    {
        if let Some(rest) = t.strip_prefix(word) {
            if rest.is_empty() || rest.starts_with(' ') {
                return (Some(mode), rest.trim_start());
            }
        }
    }
    (None, text)
}

/// Does `title` or `url` contain every word of `text` (case-insensitive)?
fn matches_words(text: &str, title: &str, url: &str) -> bool {
    let hay = format!("{} {}", title.to_lowercase(), url.to_lowercase());
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    !words.is_empty() && words.iter().all(|w| hay.contains(w.as_str()))
}

/// The open tabs that match `text` (empty text: all of them, in tab order).
fn open_tab_rows(ctx: &QueryCtx<'_>, text: &str, limit: usize) -> Vec<AddressSuggestion> {
    ctx.open_tabs
        .iter()
        .filter(|t| t.private == ctx.private && Some(t.id) != ctx.current_tab)
        .filter(|t| crate::bookmarks::bookmarkable(&t.url) && !crate::blocker::is_internal(&t.url))
        .filter(|t| text.trim().is_empty() || matches_words(text, &t.title, &t.url))
        .take(limit)
        .map(|t| {
            let title =
                if t.title.trim().is_empty() { urlclean::host_of(&t.url).unwrap_or_default() } else { t.title.clone() };
            let mut row = AddressSuggestion::new(t.url.clone(), title, AddressSuggestionKind::OpenTab, t.url.clone());
            row.tab_id = Some(t.id);
            row
        })
        .collect()
}

/// Tabs open on the other synced devices that match `text`, from what the last sync stored
/// (no request is made). Never for a private window.
fn synced_tab_rows(store: &Store, ctx: &QueryCtx<'_>, text: &str, limit: usize) -> Vec<AddressSuggestion> {
    if ctx.private || limit == 0 {
        return Vec::new();
    }
    let Ok(all) = crate::sync::coll::remote_tabs(&store.conn) else { return Vec::new() };
    let names = crate::sync::coll::device_names(&store.conn).unwrap_or_default();
    let mut out = Vec::new();
    for (device, data) in all {
        let name = names.get(&device).cloned().unwrap_or_else(|| "another device".to_string());
        let windows = data.get("windows").and_then(|w| w.as_array()).cloned().unwrap_or_default();
        for w in windows {
            for t in w.get("tabs").and_then(|t| t.as_array()).cloned().unwrap_or_default() {
                let url = t.get("url").and_then(|u| u.as_str()).unwrap_or("");
                let title = t.get("title").and_then(|u| u.as_str()).unwrap_or("");
                if !crate::bookmarks::bookmarkable(url) || out.iter().any(|r: &AddressSuggestion| r.url == url) {
                    continue;
                }
                if text.trim().is_empty() || matches_words(text, title, url) {
                    let shown = if title.trim().is_empty() {
                        urlclean::host_of(url).unwrap_or_default()
                    } else {
                        title.to_string()
                    };
                    let mut row = AddressSuggestion::new(url, shown, AddressSuggestionKind::SyncedTab, url);
                    row.device = Some(name.clone());
                    out.push(row);
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// The address bar's rows on Windows (0.35.0): [`query`] plus up to [`MAX_TAB_ROWS`] open tabs
/// of the window's kind ("Switch to tab") and as many synced tabs, which take the place of the
/// last history rows. With a mode (a chip, or `@tabs` etc. typed first) only that source is
/// listed, with no search row and no inline completion.
pub fn query_with(
    store: &Store,
    text: &str,
    search_template: &str,
    ctx: &QueryCtx<'_>,
) -> (Vec<AddressSuggestion>, Option<InlineCompletion>) {
    let (parsed, rest) = if ctx.parse_modes { parse_mode(text) } else { (None, text) };
    let mode = ctx.mode.or(parsed);
    let rest = rest.trim();
    if let Some(mode) = mode {
        let rows: Vec<AddressSuggestion> = match mode {
            AddressMode::Tabs => {
                let mut rows = open_tab_rows(ctx, rest, MAX_ROWS);
                let room = MAX_ROWS - rows.len();
                rows.extend(synced_tab_rows(store, ctx, rest, room));
                rows
            }
            AddressMode::Bookmarks if !rest.is_empty() => store
                .search_bookmarks_ranked(rest)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|b| {
                    b.url.map(|u| AddressSuggestion::new(u.clone(), b.title, AddressSuggestionKind::Bookmark, u))
                })
                .take(MAX_ROWS)
                .collect(),
            AddressMode::History if !rest.is_empty() => store
                .suggest(rest, MAX_ROWS as u32)
                .unwrap_or_default()
                .into_iter()
                .map(|(u, t)| {
                    let t = if t.trim().is_empty() { urlclean::host_of(&u).unwrap_or_default() } else { t };
                    AddressSuggestion::new(u.clone(), t, AddressSuggestionKind::History, u)
                })
                .collect(),
            _ => Vec::new(),
        };
        return (rows, None);
    }
    let (mut entries, inline) = query(store, text, search_template);
    if entries.is_empty() {
        return (entries, inline);
    }
    let tabs = open_tab_rows(ctx, text, MAX_TAB_ROWS);
    let synced = synced_tab_rows(store, ctx, text, MAX_TAB_ROWS);
    let keep =
        MAX_ROWS.saturating_sub(tabs.len() + synced.len()).max(3).max(inline.as_ref().map_or(0, |i| i.index + 1));
    entries.truncate(keep);
    entries.extend(tabs);
    entries.extend(synced);
    (entries, inline)
}

/// May the user remove this row from the history (Shift+Delete, "×")? History rows only.
pub fn removable(row: &AddressSuggestion) -> bool {
    row.kind == AddressSuggestionKind::History
}

/// The suggestions for `text` (`search_template`: the settings' search URL template).
/// Nothing for blank input.
pub fn suggestions(store: &Store, text: &str, search_template: &str) -> Vec<AddressSuggestion> {
    let picked = store.input_history_matches(text, 2).unwrap_or_default();
    suggestions_with(store, text, search_template, &picked)
}

/// [`suggestions`] with the input-history matches already looked up (`picked`, best first).
fn suggestions_with(
    store: &Store,
    text: &str,
    search_template: &str,
    picked: &[(String, String)],
) -> Vec<AddressSuggestion> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(MAX_ROWS);
    let url = urlclean::input_to_url(text, search_template);
    let is_search = url == urlclean::search_url(text, search_template);
    out.push(AddressSuggestion::new(
        url.clone(),
        text.to_string(),
        if is_search { AddressSuggestionKind::Search } else { AddressSuggestionKind::Url },
        text.to_string(),
    ));
    let mut seen: Vec<String> = vec![url];
    let mut push = |url: String, title: String, kind: AddressSuggestionKind, out: &mut Vec<AddressSuggestion>| {
        if out.len() >= MAX_ROWS || seen.contains(&url) {
            return;
        }
        seen.push(url.clone());
        let title = if title.trim().is_empty() { urlclean::host_of(&url).unwrap_or_default() } else { title };
        out.push(AddressSuggestion::new(url.clone(), title, kind, url));
    };
    let now = crate::storage::now_ms();
    // 0.35.0: bookmarks by frecency too (a never visited one as one visit on the day it was
    // added), ranked by the store in one query.
    let bookmarks = store.search_bookmarks_ranked(text).unwrap_or_default();
    // 0.35.0: pages the user picked before for this text (input history), right after the
    // search row.
    for (url, title) in picked.iter().cloned() {
        let kind = if bookmarks.iter().any(|b| b.url.as_deref() == Some(url.as_str())) {
            AddressSuggestionKind::Bookmark
        } else {
            AddressSuggestionKind::History
        };
        push(url, title, kind, &mut out);
    }
    // The site being typed: its home page, then its best pages.
    if let Some(site) = typed_site(store, text, &bookmarks, now) {
        push(site.root, site.title, site.kind, &mut out);
        for (url, title) in site.pages.into_iter().take(SITE_PAGES) {
            push(url, title, AddressSuggestionKind::History, &mut out);
        }
    }
    // Bookmarks (a few), then history by frecency.
    for b in bookmarks.into_iter().take(3) {
        if let Some(url) = b.url {
            push(url, b.title, AddressSuggestionKind::Bookmark, &mut out);
        }
    }
    for (url, title) in store.suggest(text, MAX_ROWS as u32 + 3).unwrap_or_default() {
        push(url, title, AddressSuggestionKind::History, &mut out);
    }
    out
}

/// Search suggestions under the local rows (0.15.0): at most this many...
pub const MAX_SEARCH_SUGGESTIONS: usize = 5;
/// ...and never more rows than this in all (the local rows keep their place).
pub const MAX_ALL_ROWS: usize = 10;

/// The rows shown once the search engine's suggestions for `typed` arrived: `entries` (the
/// local rows, unchanged and in order), then the suggestions that are neither the typed text
/// nor a search already listed, each searching itself. `None` when nothing new remains (the
/// popup then stays as it is).
pub fn with_search_suggestions(
    entries: &[AddressSuggestion],
    typed: &str,
    suggestions: &[String],
    search_template: &str,
) -> Option<Vec<AddressSuggestion>> {
    let typed_l = typed.trim().to_lowercase();
    let room = MAX_SEARCH_SUGGESTIONS.min(MAX_ALL_ROWS.saturating_sub(entries.len()));
    let mut out = entries.to_vec();
    for s in suggestions {
        if out.len() - entries.len() >= room {
            break;
        }
        let s = s.trim();
        let url = urlclean::search_url(s, search_template);
        let lower = s.to_lowercase();
        let dup = lower == typed_l
            || out.iter().any(|e| {
                e.url == url
                    || (matches!(e.kind, AddressSuggestionKind::Search | AddressSuggestionKind::SearchSuggestion)
                        && e.title.to_lowercase() == lower)
            });
        if s.is_empty() || dup {
            continue;
        }
        out.push(AddressSuggestion::new(url, s, AddressSuggestionKind::SearchSuggestion, s));
    }
    (out.len() > entries.len()).then_some(out)
}

/// A site whose name the user is typing (`yo` → `https://www.youtube.com/`).
struct Site {
    root: String,
    title: String,
    kind: AddressSuggestionKind,
    /// Its other history pages, highest frecency first.
    pages: Vec<(String, String)>,
}

/// The site whose host the typed text begins (scheme and `www.` as in [`inline_completion`]):
/// of the history pages and bookmarks on such hosts, the origin with the highest frecency (0.35.0;
/// a bookmark counts as one visit on the day it was added). Nothing once the text goes past the
/// host.
fn typed_site(store: &Store, typed: &str, bookmarks: &[crate::bookmarks::Bookmark], now: i64) -> Option<Site> {
    let typed_l = typed.trim().to_lowercase();
    if typed_l.is_empty() || typed_l.chars().any(char::is_whitespace) {
        return None;
    }
    let rest = typed_l.strip_prefix("https://").or_else(|| typed_l.strip_prefix("http://")).unwrap_or(&typed_l);
    let start = rest.strip_prefix("www.").unwrap_or(rest);
    if start.is_empty() || start.contains(['/', '?', '#']) {
        return None;
    }
    struct Origin {
        root: String,
        score: f64,
        title: Option<String>,
        bookmarked: Option<String>,
        pages: Vec<(String, String)>,
    }
    let mut origins: Vec<Origin> = Vec::new();
    let mut add = |url: &str, title: &str, score: f64, bookmark: bool| {
        let Some(origin) = urlclean::origin_of(url) else { return };
        let root = format!("{origin}/");
        if completion_rest(&typed_l, &root.to_lowercase()).is_none() {
            return;
        }
        let i = match origins.iter().position(|o| o.root == root) {
            Some(i) => i,
            None => {
                origins.push(Origin {
                    root: root.clone(),
                    score: 0.0,
                    title: None,
                    bookmarked: None,
                    pages: Vec::new(),
                });
                origins.len() - 1
            }
        };
        let o = &mut origins[i];
        o.score += score;
        if url == root {
            if bookmark {
                o.bookmarked.get_or_insert_with(|| title.to_string());
            } else {
                o.title.get_or_insert_with(|| title.to_string());
            }
        } else if !bookmark {
            o.pages.push((url.to_string(), title.to_string()));
        }
    };
    for (url, title, frecency) in store.pages_starting_with(start, 200).unwrap_or_default() {
        add(&url, &title, crate::frecency::score_at(frecency, now), false);
    }
    for b in bookmarks {
        if let Some(url) = &b.url {
            add(url, &b.title, crate::frecency::score_at(crate::frecency::bookmark_frecency(b.added), now), true);
        }
    }
    // The origin with the highest frecency (the sum of its pages' scores today); on a tie the
    // one met first (history is sorted by frecency).
    let best = origins.into_iter().reduce(|a, b| if b.score > a.score { b } else { a })?;
    let kind = if best.bookmarked.is_some() { AddressSuggestionKind::Bookmark } else { AddressSuggestionKind::History };
    let title = best.title.or(best.bookmarked).filter(|t| !t.trim().is_empty()).unwrap_or_default();
    Some(Site { root: best.root, title, kind, pages: best.pages })
}

/// The inline completion from the input history (0.35.0): the page the user picked most often
/// for text that starts like this one completes the address bar, a deeper page too (the user
/// chose it for this text), when its address begins with the typed text. The row moves first.
fn adaptive_completion(url: &str, typed: &str, entries: &[AddressSuggestion]) -> Option<InlineCompletion> {
    let typed = typed.trim();
    if typed.is_empty() || typed.chars().any(char::is_whitespace) {
        return None;
    }
    let url = url.to_string();
    let index = entries.iter().position(|e| e.url == url)?;
    let typed_l = typed.to_lowercase();
    let url_l = url.to_lowercase();
    let rest = completion_rest(&typed_l, &url_l)?;
    let rest = match url.len() == url_l.len() {
        true => url.get(url.len() - rest.len()..).unwrap_or(rest),
        false => rest,
    };
    let no_scheme = url_l.split_once("://").map_or("", |(_, r)| r);
    let root = !no_scheme.trim_end_matches('/').contains('/');
    let rest = if root { rest.strip_suffix('/').unwrap_or(rest) } else { rest };
    if rest.is_empty() {
        return None;
    }
    Some(InlineCompletion { text: format!("{typed}{rest}"), url, index })
}

/// What follows `typed_l` in `url_l` (both lowercase) when the typed text begins the URL: a
/// typed scheme or `www.` is matched as typed, otherwise both are ignored.
fn completion_rest<'a>(typed_l: &str, url_l: &'a str) -> Option<&'a str> {
    let no_scheme = url_l.strip_prefix("https://").or_else(|| url_l.strip_prefix("http://"))?;
    let bare = no_scheme.strip_prefix("www.").unwrap_or(no_scheme);
    let target = if typed_l.starts_with("http://") || typed_l.starts_with("https://") {
        url_l
    } else if typed_l.starts_with("www.") {
        no_scheme
    } else {
        bare
    };
    target.strip_prefix(typed_l)
}

/// Inline autocomplete (Krunk 0.6.0): the text the address bar shows completed while the user
/// types, like Chrome and Firefox. Only an address is completed, never a search: the typed
/// text must be a prefix of a bookmark's or history page's URL once its scheme and `www.`
/// are ignored (a typed scheme or `www.` is matched as typed), and it must not contain a
/// space. From the first character on (0.10.2; it used to take two). While the text is still
/// within the host only a site's home page is completed (to its host, without the trailing
/// slash), never a deeper page; past the host, the first matching row's full URL. The first
/// matching row wins; the completion keeps what the user typed and appends the rest. Enter
/// goes to that row's URL.
pub fn inline_completion(typed: &str, entries: &[AddressSuggestion]) -> Option<InlineCompletion> {
    let typed = typed.trim();
    if typed.is_empty() || typed.chars().any(char::is_whitespace) {
        return None;
    }
    let typed_l = typed.to_lowercase();
    let typed_rest = typed_l.strip_prefix("https://").or_else(|| typed_l.strip_prefix("http://")).unwrap_or(&typed_l);
    let in_host = !typed_rest.contains('/');
    for (index, e) in entries.iter().enumerate() {
        if matches!(
            e.kind,
            AddressSuggestionKind::Search | AddressSuggestionKind::Url | AddressSuggestionKind::SearchSuggestion
        ) {
            continue;
        }
        let url_l = e.url.to_lowercase();
        let Some(rest) = completion_rest(&typed_l, &url_l) else { continue };
        let no_scheme = url_l.split_once("://").map_or("", |(_, r)| r);
        // A root page completes to its host (no trailing slash); anything else to the full URL.
        let root = !no_scheme.trim_end_matches('/').contains('/');
        if in_host && !root {
            continue;
        }
        // The URL's own case for the completed part (a video id or path is case-sensitive):
        // the same bytes of the URL when lowercasing kept its length (ASCII), else lowercase.
        let rest = match e.url.len() == url_l.len() {
            true => e.url.get(e.url.len() - rest.len()..).unwrap_or(rest),
            false => rest,
        };
        let rest = if root { rest.strip_suffix('/').unwrap_or(rest) } else { rest };
        if rest.is_empty() {
            continue;
        }
        return Some(InlineCompletion { text: format!("{typed}{rest}"), url: e.url.clone(), index });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::BOOKMARKS_BAR;

    fn row(url: &str, kind: AddressSuggestionKind) -> AddressSuggestion {
        AddressSuggestion::new(url, String::new(), kind, url)
    }

    #[test]
    fn inline_completion_rules() {
        use AddressSuggestionKind::*;
        let rows = vec![
            row("https://duckduckgo.com/?q=exa", Search),
            row("https://www.example.com/", Bookmark),
            row("https://example.org/docs/intro", History),
            row("http://exam.test/", History),
        ];
        let c = |t: &str| inline_completion(t, &rows);
        // A host prefix completes to the host of the first matching row (no trailing slash).
        let got = c("exa").unwrap();
        assert_eq!((got.text.as_str(), got.url.as_str(), got.index), ("example.com", "https://www.example.com/", 1));
        // The user's case is kept for the typed part.
        assert_eq!(c("EXA").unwrap().text, "EXAmple.com");
        // Past the host: the full URL of the row that still matches.
        assert_eq!(c("example.org/d").unwrap().text, "example.org/docs/intro");
        // A typed scheme or www. is matched literally.
        assert_eq!(c("https://www.exa").unwrap().text, "https://www.example.com");
        assert_eq!(c("www.exa").unwrap().text, "www.example.com");
        // With a scheme the scheme must match too: the http:// row is skipped for "https://exam",
        // and within the host a deeper page is never completed (0.10.2).
        assert!(c("https://exam").is_none());
        assert_eq!(c("https://example.org/").unwrap().text, "https://example.org/docs/intro");
        assert_eq!(c("http://exam.").unwrap().text, "http://exam.test");
        // One character is enough (0.10.2).
        assert_eq!(c("e").unwrap().text, "example.com");
        // Searches are never completed: a space, or no matching address.
        assert!(c("exa mple").is_none());
        assert!(c("zzz").is_none());
        assert!(c("   ").is_none());
        // The typed text equal to a row is not "completed" with nothing.
        assert!(inline_completion("example.com", &[row("https://example.com/", History)]).is_none());
        // A mid-word match only counts as a prefix of the host, never inside it.
        assert!(inline_completion("ample", &rows).is_none());
    }

    const DDG: &str = "https://duckduckgo.com/?q={searchTerms}";

    fn store() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://www.rust-lang.org/", "Rust Programming Language", 1_700_000_000_000).unwrap();
        s.record_visit("https://www.rust-lang.org/", "Rust Programming Language", 1_700_000_001_000).unwrap();
        s.record_visit("https://docs.rs/serde", "serde - Rust", 1_700_000_002_000).unwrap();
        s.record_visit("https://example.com/", "Example Domain", 1_700_000_003_000).unwrap();
        s.add_bookmark(BOOKMARKS_BAR, "Rust by Example", "https://doc.rust-lang.org/rust-by-example/").unwrap();
        s.add_bookmark(BOOKMARKS_BAR, "Rust home", "https://www.rust-lang.org/").unwrap();
        s
    }

    #[test]
    fn blank_input_offers_nothing() {
        assert!(suggestions(&store(), "   ", DDG).is_empty());
    }

    #[test]
    fn search_row_first_then_bookmarks_and_history_without_duplicates() {
        let got = suggestions(&store(), "rust", DDG);
        assert_eq!(got[0].kind, AddressSuggestionKind::Search);
        assert_eq!(got[0].url, "https://duckduckgo.com/?q=rust");
        assert_eq!(got[0].fill, "rust");
        let urls: Vec<&str> = got.iter().map(|s| s.url.as_str()).collect();
        assert!(urls.contains(&"https://doc.rust-lang.org/rust-by-example/"), "{urls:?}");
        assert!(urls.contains(&"https://www.rust-lang.org/"), "{urls:?}");
        assert!(urls.contains(&"https://docs.rs/serde"), "serde's title mentions Rust: {urls:?}");
        assert!(!urls.contains(&"https://example.com/"));
        assert_eq!(
            urls.iter().filter(|u| **u == "https://www.rust-lang.org/").count(),
            1,
            "a bookmark that is also in history appears once"
        );
        let bm = got.iter().find(|s| s.url == "https://www.rust-lang.org/").unwrap();
        assert_eq!(bm.kind, AddressSuggestionKind::Bookmark);
        assert_eq!(bm.fill, "https://www.rust-lang.org/");
        assert!(got.len() <= MAX_ROWS);
    }

    #[test]
    fn typed_address_is_a_url_row() {
        let got = suggestions(&store(), "example.com", DDG);
        assert_eq!(got[0].kind, AddressSuggestionKind::Url);
        assert_eq!(got[0].url, "https://example.com/");
        assert_eq!(got[0].title, "example.com");
        assert!(
            !got.iter().skip(1).any(|s| s.url == "https://example.com/" && s.kind == AddressSuggestionKind::History),
            "the history row equal to the typed address is not repeated: {got:?}"
        );
        assert_eq!(height_css(1), 46.0);
        assert_eq!(height_css(7), 8.0 + 7.0 * 38.0);
    }

    #[test]
    fn a_typed_site_comes_first_with_its_pages_under_it() {
        let s = Store::open_in_memory().unwrap();
        let watch = "https://www.youtube.com/watch?v=afI-E63m5Ag";
        for t in 0..5 {
            s.record_visit(watch, "A video - YouTube", 1_700_000_000_000 + t).unwrap();
        }
        s.record_visit("https://www.youtube.com/feed/subscriptions", "Subscriptions - YouTube", 1_700_000_010_000)
            .unwrap();
        s.record_visit("https://www.youtube.com/", "YouTube", 1_700_000_020_000).unwrap();
        s.record_visit("https://yourbank.example/login", "Your bank", 1_700_000_030_000).unwrap();
        s.record_visit("https://news.example/yo-yo-tricks", "Yo-yo tricks", 1_700_000_040_000).unwrap();
        for typed in ["y", "yo", "YOU", "www.you", "https://www.yo"] {
            let (rows, inline) = query(&s, typed, DDG);
            let inline = inline.unwrap_or_else(|| panic!("{typed}: no completion"));
            assert_eq!((inline.url.as_str(), inline.index), ("https://www.youtube.com/", 0), "{typed}");
            assert_eq!(rows[0].url, "https://www.youtube.com/", "{typed}");
            assert_eq!(rows[0].title, "YouTube");
            assert!(
                matches!(rows[1].kind, AddressSuggestionKind::Search | AddressSuggestionKind::Url),
                "{typed}: what Enter did before comes next"
            );
            assert_eq!(rows[2].url, watch, "{typed}: the site's most visited page under it");
            assert_eq!(rows[3].url, "https://www.youtube.com/feed/subscriptions", "{typed}");
        }
        assert_eq!(query(&s, "yo", DDG).1.unwrap().text, "youtube.com");
        assert_eq!(query(&s, "www.yo", DDG).1.unwrap().text, "www.youtube.com");
        // The other pages mentioning the text still follow.
        let urls: Vec<String> = query(&s, "yo", DDG).0.into_iter().map(|r| r.url).collect();
        assert!(urls.contains(&"https://news.example/yo-yo-tricks".to_string()), "{urls:?}");
        // A home page never visited still comes first, titled with its host.
        let s2 = Store::open_in_memory().unwrap();
        s2.record_visit(watch, "A video - YouTube", 1_700_000_000_000).unwrap();
        let (rows, inline) = query(&s2, "yo", DDG);
        assert_eq!(inline.unwrap().text, "youtube.com");
        assert_eq!((rows[0].url.as_str(), rows[0].title.as_str()), ("https://www.youtube.com/", "www.youtube.com"));
        assert_eq!(rows[2].url, watch);
        // Past the host the page itself completes; no site row once a path is typed.
        let (rows, inline) = query(&s, "youtube.com/w", DDG);
        assert_eq!(inline.unwrap().text, "youtube.com/watch?v=afI-E63m5Ag");
        assert_eq!(rows[0].url, watch);
        // The most visited of several matching sites wins.
        let (_, inline) = query(&s, "you", DDG);
        assert_eq!(inline.unwrap().url, "https://www.youtube.com/");
        let (_, inline) = query(&s, "your", DDG);
        assert_eq!(inline.unwrap().url, "https://yourbank.example/");
        // Words are searched, never completed.
        let (rows, inline) = query(&s, "yo yo", DDG);
        assert!(inline.is_none());
        assert_eq!(rows[0].kind, AddressSuggestionKind::Search);
    }

    #[test]
    fn first_row_agrees_with_input_to_url() {
        // 0.15.0: what the first row says is what Enter does.
        let s = store();
        for (typed, kind) in [
            ("test.test", AddressSuggestionKind::Search),
            ("me@example.com", AddressSuggestionKind::Search),
            ("3.14", AddressSuggestionKind::Search),
            ("example.com", AddressSuggestionKind::Url),
            ("foo.dev", AddressSuggestionKind::Url),
            ("192.168.1.1", AddressSuggestionKind::Url),
            ("localhost:3000", AddressSuggestionKind::Url),
            ("http://test.test", AddressSuggestionKind::Url),
            ("nas.local", AddressSuggestionKind::Url),
            ("[::1]", AddressSuggestionKind::Url),
        ] {
            let (rows, inline) = query(&s, typed, DDG);
            assert_eq!(rows[0].kind, kind, "{typed}");
            assert_eq!(rows[0].url, urlclean::input_to_url(typed, DDG), "{typed}");
            assert!(inline.is_none(), "{typed}");
        }
        // A visited made-up host is still completed from history (the row goes there), but
        // typed out in full it is searched, as Enter does.
        s.record_visit("http://test.test/", "Test server", 1_700_000_010_000).unwrap();
        let (rows, inline) = query(&s, "test.te", DDG);
        assert_eq!(inline.unwrap().url, "http://test.test/");
        assert_eq!(rows[0].url, "http://test.test/");
        let (rows, inline) = query(&s, "test.test", DDG);
        assert!(inline.is_none());
        assert_eq!(rows[0].kind, AddressSuggestionKind::Search);
    }

    #[test]
    fn search_suggestions_go_under_the_local_rows() {
        use AddressSuggestionKind::*;
        let local = vec![
            AddressSuggestion::new("https://duckduckgo.com/?q=why+do", "why do", Search, "why do"),
            row("https://whydo.example/", History),
            AddressSuggestion::new(
                "https://duckduckgo.com/?q=why+do+cats+purr",
                "why do cats purr - DuckDuckGo",
                History,
                "https://duckduckgo.com/?q=why+do+cats+purr",
            ),
        ];
        let got: Vec<String> = ["Why Do", "why do cats purr", "why do we yawn", "WHY DO WE YAWN", "  ", "why don't we"]
            .map(String::from)
            .to_vec();
        let rows = with_search_suggestions(&local, "why do", &got, DDG).unwrap();
        assert_eq!(&rows[..3], &local[..], "the local rows stay as they were");
        let added: Vec<(&str, &str, AddressSuggestionKind)> =
            rows[3..].iter().map(|r| (r.title.as_str(), r.url.as_str(), r.kind)).collect();
        assert_eq!(
            added,
            [
                ("why do we yawn", "https://duckduckgo.com/?q=why+do+we+yawn", SearchSuggestion),
                ("why don't we", "https://duckduckgo.com/?q=why+don%27t+we", SearchSuggestion),
            ],
            "the typed text, a search in history and repeats are dropped"
        );
        assert_eq!(rows[3].fill, "why do we yawn", "the bar shows the words, not the URL");
        // Nothing new: no change.
        assert_eq!(with_search_suggestions(&local, "why do", &["why do".into()], DDG), None);
        assert_eq!(with_search_suggestions(&local, "why do", &[], DDG), None);
        // At most MAX_SEARCH_SUGGESTIONS, and MAX_ALL_ROWS in all.
        let many: Vec<String> = (0..8).map(|i| format!("why do {i}")).collect();
        assert_eq!(with_search_suggestions(&local, "why do", &many, DDG).unwrap().len(), 3 + MAX_SEARCH_SUGGESTIONS);
        let full: Vec<AddressSuggestion> =
            (0..MAX_ROWS).map(|i| row(&format!("https://h{i}.example/"), History)).collect();
        assert_eq!(with_search_suggestions(&full, "why do", &many, DDG).unwrap().len(), MAX_ALL_ROWS);
        // Suggestions are never completed inline.
        let rows = vec![row("https://duckduckgo.com/?q=ex", SearchSuggestion)];
        assert!(inline_completion("duckduckgo", &rows).is_none());
        assert_eq!(height_css(MAX_ALL_ROWS), 8.0 + 10.0 * 38.0);
    }

    #[test]
    fn a_page_without_title_shows_its_host() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://notitle.example/page", "", 1_700_000_000_000).unwrap();
        let got = suggestions(&s, "notitle", DDG);
        assert_eq!(got[1].title, "notitle.example");
    }

    const T: &str = "https://search.example/?q={searchTerms}";

    #[test]
    fn a_picked_page_ranks_first_the_next_time() {
        let s = Store::open_in_memory().unwrap();
        let now = crate::storage::now_ms();
        for i in 0..20 {
            s.record_visit("https://github.com/", "GitHub", now - i * 1000).unwrap();
        }
        s.record_visit("https://github.com/krunk/browser/issues", "Issues", now).unwrap();
        // Before: the site itself completes.
        let (_, inline) = query(&s, "gi", T);
        assert_eq!(inline.unwrap().url, "https://github.com/");
        // The user picks the issues page for "gi"; next time it completes and comes first.
        s.record_input_pick("gi", "https://github.com/krunk/browser/issues", now).unwrap();
        let (rows, inline) = query(&s, "gi", T);
        let inline = inline.unwrap();
        assert_eq!(inline.url, "https://github.com/krunk/browser/issues");
        assert_eq!(inline.text, "github.com/krunk/browser/issues");
        assert_eq!(inline.index, 0);
        assert_eq!(rows[0].url, "https://github.com/krunk/browser/issues");
        // Text that doesn't begin its address: listed right after the search row, no completion.
        s.record_input_pick("bugs", "https://github.com/krunk/browser/issues", now).unwrap();
        let (rows, inline) = query(&s, "bugs", T);
        assert!(inline.is_none());
        assert_eq!(rows[0].kind, AddressSuggestionKind::Search);
        assert_eq!(rows[1].url, "https://github.com/krunk/browser/issues");
    }

    #[test]
    fn the_typed_site_is_the_one_with_the_highest_frecency() {
        let s = Store::open_in_memory().unwrap();
        let now = crate::storage::now_ms();
        let day = 86_400_000;
        for i in 0..100 {
            s.record_visit("https://news-old.example/", "Old news", now - 200 * day - i).unwrap();
        }
        for d in 0..5 {
            s.record_visit("https://news-daily.example/", "Daily news", now - d * day).unwrap();
        }
        let (rows, inline) = query(&s, "news", T);
        assert_eq!(inline.unwrap().url, "https://news-daily.example/");
        assert_eq!(rows[0].url, "https://news-daily.example/");
    }

    fn tabs() -> Vec<OpenTab> {
        vec![
            OpenTab { id: 1, url: "https://news.example/today".into(), title: "Today's news".into(), private: false },
            OpenTab { id: 2, url: "https://mail.example/".into(), title: "Inbox".into(), private: false },
            OpenTab { id: 3, url: "https://news.example/secret".into(), title: "Private news".into(), private: true },
            OpenTab { id: 4, url: "https://krunk.invalid/newtab".into(), title: "New tab".into(), private: false },
        ]
    }

    #[test]
    fn switch_to_tab_rows_follow_the_window_kind() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://news.example/", "News", crate::storage::now_ms()).unwrap();
        let t = tabs();
        let ctx = QueryCtx { open_tabs: &t, current_tab: Some(2), ..Default::default() };
        let (rows, _) = query_with(&s, "news", T, &ctx);
        let open: Vec<(Option<u32>, &str)> = rows
            .iter()
            .filter(|r| r.kind == AddressSuggestionKind::OpenTab)
            .map(|r| (r.tab_id, r.url.as_str()))
            .collect();
        assert_eq!(open, [(Some(1), "https://news.example/today")]);
        let first_tab = rows.iter().position(|r| r.kind == AddressSuggestionKind::OpenTab).unwrap();
        assert!(
            rows[..first_tab].iter().any(|r| r.kind == AddressSuggestionKind::Search),
            "the ordinary rows come first"
        );
        // A private window gets only its private tabs.
        let ctx = QueryCtx { open_tabs: &t, private: true, ..Default::default() };
        let (rows, _) = query_with(&s, "news", T, &ctx);
        let open: Vec<Option<u32>> =
            rows.iter().filter(|r| r.kind == AddressSuggestionKind::OpenTab).map(|r| r.tab_id).collect();
        assert_eq!(open, [Some(3)]);
        // The tab the bar belongs to is never offered to itself.
        let ctx = QueryCtx { open_tabs: &t, current_tab: Some(1), ..Default::default() };
        let (rows, _) = query_with(&s, "news", T, &ctx);
        assert!(rows.iter().all(|r| r.tab_id.is_none()));
    }

    #[test]
    fn modes_list_one_source_without_a_search_row() {
        let s = Store::open_in_memory().unwrap();
        let now = crate::storage::now_ms();
        s.record_visit("https://news.example/archive", "News archive", now).unwrap();
        s.add_bookmark(crate::storage::BOOKMARKS_BAR, "News bookmark", "https://news.example/bm").unwrap();
        let t = tabs();
        let ctx = QueryCtx { open_tabs: &t, parse_modes: true, ..Default::default() };
        assert_eq!(parse_mode("@tabs news"), (Some(AddressMode::Tabs), "news"));
        assert_eq!(parse_mode("@bookmarks"), (Some(AddressMode::Bookmarks), ""));
        assert_eq!(parse_mode("@tabsy x"), (None, "@tabsy x"));
        assert_eq!(parse_mode("news @tabs"), (None, "news @tabs"));
        let (rows, inline) = query_with(&s, "@tabs news", T, &ctx);
        assert!(inline.is_none());
        assert_eq!(rows.iter().map(|r| r.tab_id).collect::<Vec<_>>(), [Some(1)]);
        // Empty @tabs: every tab of the window's kind (not krunk:// pages).
        let (rows, _) = query_with(&s, "@tabs ", T, &ctx);
        assert_eq!(rows.iter().map(|r| r.tab_id).collect::<Vec<_>>(), [Some(1), Some(2)]);
        let (rows, _) = query_with(&s, "@bookmarks news", T, &ctx);
        assert_eq!(
            rows.iter().map(|r| (r.kind, r.url.as_str())).collect::<Vec<_>>(),
            [(AddressSuggestionKind::Bookmark, "https://news.example/bm")]
        );
        let (rows, _) = query_with(&s, "@history news", T, &ctx);
        assert_eq!(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["https://news.example/archive"]);
        // A chip set by the shell works without the prefix; without parse_modes the prefix is text.
        let chip = QueryCtx { open_tabs: &t, mode: Some(AddressMode::Tabs), ..Default::default() };
        assert_eq!(query_with(&s, "inbox", T, &chip).0.iter().map(|r| r.tab_id).collect::<Vec<_>>(), [Some(2)]);
        let plain = QueryCtx { open_tabs: &t, ..Default::default() };
        assert_eq!(query_with(&s, "@tabs news", T, &plain).0[0].kind, AddressSuggestionKind::Search);
    }

    #[test]
    fn synced_tabs_come_from_the_last_sync_only() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://recipes.example/", "Recipes", crate::storage::now_ms()).unwrap();
        let none = QueryCtx::default();
        assert!(query_with(&s, "recipe", T, &none).0.iter().all(|r| r.kind != AddressSuggestionKind::SyncedTab));
        crate::sync::local::meta_set(
            &s.conn,
            "remote_tabs",
            r#"{"phone1":{"device":"phone1","updated":1,"windows":[{"active":0,"tabs":[{"url":"https://recipes.example/soup","title":"Soup recipe"},{"url":"krunk://settings","title":"Settings"}]}]}}"#,
        )
        .unwrap();
        crate::sync::local::meta_set(&s.conn, "device_names", r#"{"phone1":"Pixel"}"#).unwrap();
        let (rows, _) = query_with(&s, "recipe", T, &none);
        let synced: Vec<(&str, Option<&str>)> = rows
            .iter()
            .filter(|r| r.kind == AddressSuggestionKind::SyncedTab)
            .map(|r| (r.url.as_str(), r.device.as_deref()))
            .collect();
        assert_eq!(synced, [("https://recipes.example/soup", Some("Pixel"))]);
        let private = QueryCtx { private: true, ..Default::default() };
        assert!(query_with(&s, "recipe", T, &private).0.iter().all(|r| r.kind != AddressSuggestionKind::SyncedTab));
        // Only history rows can be removed.
        assert!(removable(&row("https://a.example/", AddressSuggestionKind::History)));
        assert!(!removable(&row("https://a.example/", AddressSuggestionKind::Bookmark)));
        assert!(!removable(rows.iter().find(|r| r.kind == AddressSuggestionKind::Search).unwrap()));
    }
}
