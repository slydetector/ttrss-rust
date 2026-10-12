/**
 * Phase 1 shell: toolbar + feed tree (leading pane) + placeholder center
 * pane. Layout mirrors the classic BorderContainer shell (index.php).
 */
import {useCallback, useEffect, useState} from "react";
import {enabledPlugins, initCsrf, rpc, toolbarPluginButtons, uiThemeName} from "./api";
import {
	PluginDialogs,
	installPluginGlobals,
	setPluginDialogOpener,
	setPluginFeedOpener,
	type PluginDialog,
} from "./plugins";
import type {CounterEntry, FeedTreeDoc, Selection} from "./feeds";
import {applyCounters, loadExpanded, normalizeDoc, saveExpanded, findNode, FEED} from "./feeds";
import {FeedTree} from "./components/FeedTree";
import {Toolbar} from "./components/Toolbar";
import {useHeadlines, HeadlinesToolbarSection, HeadlinesToolbarForm, HeadlinesFrame} from "./components/Headlines";
import {SubscribeDialog, EditFeedDialog, SearchDialog, FilterFeedsDialog, HotkeyHelpDialog} from "./dialogs";
import {PrefsView} from "./prefs";
import {loadHotkeyMap, useHotkeys, type HotkeyMap} from "./hotkeys";
import {stepFeed} from "./feeds";
import {Notify, notify, NOTIFY_INFO} from "./notify";
import {__} from "./i18n";

type Boot =
	| {kind: "loading"}
	| {kind: "ready"; doc: FeedTreeDoc}
	| {kind: "error"; message: string};

/** the tree node's title (qmcRemoveFeed's confirm prompt). */
function findName(doc: FeedTreeDoc, bareId: number): string {
	const n = findNode(doc, `FEED:${bareId}`);
	return n?.name ?? "";
}

export default function App() {
	const [boot, setBoot] = useState<Boot>({kind: "loading"});
	const [expanded, setExpanded] = useState<Set<string>>(() => loadExpanded());
	const [selected, setSelected] = useState<Selection>({feed: FEED.FRESH, is_cat: false});
	// the classic's Feeds._search_query / _filter_query
	const [search, setSearch] = useState<{query: string; search_language: string} | null>(null);
	const [filter, setFilter] = useState("");
	const [view, setView] = useState<"index" | "prefs">("index");
	const [dialog, setDialog] = useState<
		| {kind: "subscribe"}
		| {kind: "edit"; feedId: number}
		| {kind: "search"}
		| {kind: "filter"}
		| {kind: "hkhelp"}
		| null
	>(null);
	const [hotkeyMap, setHotkeyMap] = useState<HotkeyMap | null>(null);
	// the user's CSS theme ("" = default) — from the csrf.json bootstrap;
	// a prefs save (theme change) updates it via PrefsView's onTheme.
	const [uiReady, setUiReady] = useState(false);
	const [liveTheme, setLiveTheme] = useState("");
	// the active plugins (the bootstrap's list) — gates the ported
	// plugin behaviors + the row's plugin buttons.
	const [activePlugins, setActivePlugins] = useState<string[]>([]);
	const [toolbarPlugins, setToolbarPlugins] = useState("");
	const [pluginDialog, setPluginDialog] = useState<PluginDialog | null>(null);

	const loadTree = useCallback(async (treeFilter?: string) => {
		try {
			const doc = normalizeDoc(
				await rpc<FeedTreeDoc>("Pref_Feeds", "getfeedtree", {
					mode: 2,
					// Feeds.reload: the filter query is merged into the request
					search: treeFilter !== undefined ? treeFilter : filter || undefined,
				}),
			);
			setBoot({kind: "ready", doc});
		} catch (e) {
			setBoot({kind: "error", message: String(e)});
		}
	}, [filter]);

	const applyCountersToDoc = useCallback(
		(doc: FeedTreeDoc, counters: CounterEntry[]) => {
			applyCounters(doc, counters);
			// Re-render with the mutated tree (a new reference).
			setBoot({kind: "ready", doc: {...doc}});
		},
		[],
	);

	const loadCounters = useCallback(async (doc: FeedTreeDoc) => {
		try {
			const data = await rpc<{counters: CounterEntry[]}>("RPC", "getAllCounters", {
				feed_id_count: -1,
				label_id_count: -1,
			});
			applyCountersToDoc(doc, data.counters);
		} catch {
			/* counters are cosmetic; the tree already carries initial values */
		}
	}, [applyCountersToDoc]);

	const onNewCounters = useCallback((counters: Parameters<typeof applyCounters>[1]) => {
		setBoot((prev) => {
			if (prev.kind !== "ready") return prev;
			applyCounters(prev.doc, counters);
			return {kind: "ready", doc: {...prev.doc}};
		});
	}, []);

	useEffect(() => {
		(async () => {
			try {
				await initCsrf();
				await loadTree();
				setHotkeyMap(await loadHotkeyMap());
				setActivePlugins(enabledPlugins());
				setToolbarPlugins(toolbarPluginButtons());
				installPluginGlobals();
				setUiReady(true);
			} catch (e) {
				setBoot({kind: "error", message: String(e)});
			}
		})();
	}, [loadTree]);

	// The classic index.php `<body class="flat ttrss_main ttrss_index">`
	// (prefs.php: `ttrss_prefs`) + the `USER_CSS_THEME`
	// `<link id="theme_css" href="themes/<name>">`. The theme CSS is written
	// for the classic markup (scoped `body.ttrss_main …`), which the React
	// rows/tree reuse; the shell parts keep the base palette, re-tinted per
	// theme via the html[data-theme] variable overrides in styles.css.
	useEffect(() => {
		if (!uiReady) return;
		const b = document.body;
		b.classList.add("ttrss_main");
		if (view === "prefs") {
			b.classList.add("ttrss_prefs");
			b.classList.remove("ttrss_index");
		} else {
			b.classList.remove("ttrss_prefs");
			b.classList.add("ttrss_index");
		}
		const theme = liveTheme || uiThemeName();
		if (theme) {
			document.documentElement.dataset.theme = theme.replace(/\.css$/, "");
			let link = document.getElementById("theme_css") as HTMLLinkElement | null;
			if (!link) {
				link = document.createElement("link");
				link.id = "theme_css";
				link.rel = "stylesheet";
				document.head.appendChild(link);
			}
			if (link.href !== `../themes/${theme}`) link.href = `../themes/${theme}`;
		} else {
			delete document.documentElement.dataset.theme;
			document.getElementById("theme_css")?.remove();
		}
	}, [uiReady, view, liveTheme]);

	useEffect(() => {
		if (boot.kind === "ready") loadCounters(boot.doc);
	}, [boot.kind, loadCounters]);

	const toggle = useCallback((id: string) => {
		setExpanded((prev) => {
			const next = new Set(prev);
			if (next.has(id)) next.delete(id);
			else next.add(id);
			saveExpanded(next);
			return next;
		});
	}, []);

	const select = useCallback((feed: number, is_cat: boolean) => {
		setSelected({feed, is_cat});
	}, []);

	const bootDoc = boot.kind === "ready" ? boot.doc : null;

	// refresh the tree counters on demand (batch article ops)
	const refreshCounters = useCallback(() => {
		if (!bootDoc) return;
		void (async () => {
			try {
				const data = await rpc<{counters: CounterEntry[]}>("RPC", "getAllCounters", {
					feed_id_count: -1,
					label_id_count: -1,
				});
				applyCountersToDoc(bootDoc!, data.counters);
			} catch {
				/* counters are cosmetic */
			}
		})();
	}, [bootDoc, applyCountersToDoc]);

	useEffect(() => {
		setPluginDialogOpener(setPluginDialog);
		setPluginFeedOpener((feed) => setSelected({feed: Number(feed) || 0, is_cat: false}));
	}, []);

	const headlines = useHeadlines({
		selected,
		onNewCounters: onNewCounters,
		openFeed: (feed) => setSelected({feed, is_cat: false}),
		refreshCounters,
		enabled: boot.kind === "ready",
		search,
		cancelSearch: () => setSearch(null),
		// the note plugin's row edit entry (the classic's note.js click
		// handler) — null when the plugin is not active.
		onEditNote: activePlugins.includes("note")
			? (id) => setPluginDialog({kind: "note", id})
			: null,
	});

	// The note plugin's save reply patches the row's note (the classic's
	// note.js updates `div[data-note-for]` in place).
	const onNoteSaved = useCallback((id: number, note: string) => {
		headlines.patchArticle?.(id, (a) => ({...a, note}));
	}, [headlines]);

	// App.onActionSelected (tt-rss/js/App.js) — the qmc* switch.
	const onAction = (action: string) => {
		switch (action) {
			case "qmcLogout": {
				// public.php logout (the classic's qmcLogout → App.logout).
				const f = document.createElement("form");
				f.method = "post";
				f.action = "../public.php";
				const inp = document.createElement("input");
				inp.name = "op";
				inp.value = "logout";
				f.appendChild(inp);
				document.body.appendChild(f);
				f.submit();
				f.remove();
				return;
			}
			case "qmcPrefs":
				// prefs.php — the classic's separate page; the React app
				// renders it as a full-area view (phase 4).
				setView("prefs");
				return;
			case "qmcSearch":
				setDialog({kind: "search"});
				return;
			case "qmcFilterFeeds":
				setDialog({kind: "filter"});
				return;
			case "qmcAddFeed":
				setDialog({kind: "subscribe"});
				return;
			case "qmcEditFeed":
				if (!selected || selected.is_cat) {
					notify(__("You can't edit this kind of feed."), NOTIFY_INFO);
					return;
				}
				setDialog({kind: "edit", feedId: selected.feed});
				return;
			case "qmcRemoveFeed": {
				if (!selected || selected.is_cat) {
					notify(__("You can't unsubscribe from the category."), NOTIFY_INFO);
					return;
				}
				const name = boot.kind === "ready" ? findName(boot.doc, selected.feed) : "";
				if (!window.confirm(__("Unsubscribe from %s?").replace("%s", name || `#${selected.feed}`))) return;
				void (async () => {
					try {
						await rpc("Pref_Feeds", "remove", {ids: selected.feed, quiet: 1});
						if (selected.feed < 0) loadTree();
						// Feeds.unsubscribeFeed: the active feed is gone → the default
						setSelected({feed: FEED.FRESH, is_cat: false});
					} catch (e) {
						notify(String(e), 2);
					}
				})();
				return;
			}
			case "qmcCatchupAll": {
				// Feeds.catchupAll → RPC/catchupAll, then the tree counters refresh.
				void (async () => {
					try {
						await rpc("RPC", "catchupAll");
						refreshCounters();
						notify(__("Marked all feeds as read."), NOTIFY_INFO);
					} catch (e) {
						notify(String(e), 2);
					}
				})();
				return;
			}
			default:
				notify(`${action}: ${__("implemented in a later phase")}`, 1);
		}
	};

	// the classic's App.hotkey_actions (the v1 subset: navigation, goto,
	// selection and feed ops this shell supports)
	const hkActions: Record<string, (e: KeyboardEvent) => void> = {
		next_feed: () => stepHk(1, false),
		prev_feed: () => stepHk(-1, false),
		next_unread_feed: () => stepHk(1, true),
		prev_unread_feed: () => stepHk(-1, true),
		goto_all: () => setSelected({feed: FEED.ALL, is_cat: false}),
		goto_fresh: () => setSelected({feed: FEED.FRESH, is_cat: false}),
		goto_marked: () => setSelected({feed: FEED.STARRED, is_cat: false}),
		goto_published: () => setSelected({feed: FEED.PUBLISHED, is_cat: false}),
		goto_read: () => setSelected({feed: FEED.RECENTLY_READ, is_cat: false}),
		goto_prefs: () => onAction("qmcPrefs"),
		search_dialog: () => setDialog({kind: "search"}),
		cancel_search: () => setSearch(null),
		help_dialog: () => setDialog({kind: "hkhelp"}),
		toggle_mark: () => headlines.selActions.toggleMarked(),
		toggle_publ: () => headlines.selActions.togglePublished(),
		toggle_unread: () => headlines.selActions.toggleUnread(),
		select_all: () => headlines.selActions.selectAll(),
		select_unread: () => headlines.selActions.selectUnread(),
		select_invert: () => headlines.selActions.selectInvert(),
		select_none: () => headlines.selActions.selectNone(),
		catchup_all: () => onAction("qmcCatchupAll"),
		feed_subscribe: () => setDialog({kind: "subscribe"}),
		feed_edit: () => onAction("qmcEditFeed"),
		feed_catchup: () => {
			if (selected && !selected.is_cat) {
				void (async () => {
					try {
						const data = await rpc<{counters: CounterEntry[]}>("RPC", "catchupFeed", {
							feed_id: selected.feed,
							is_cat: false,
							mode: "",
						});
						onNewCounters(data.counters);
					} catch (e) {
						notify(String(e), 2);
					}
				})();
			}
		},
		cat_toggle_collapse: () => {
			if (selected && selected.is_cat) {
				toggle(`CAT:${selected.feed}`);
			}
		},
	};

	const stepHk = (dir: 1 | -1, unread: boolean) => {
		if (bootDoc) {
			const next = stepFeed(bootDoc, expanded, selected, dir, unread);
			if (next) setSelected(next);
		}
	};

	const cmdline = useHotkeys(hotkeyMap ? {map: hotkeyMap, actions: hkActions} : {map: {prefixes: [], actions: {}}, actions: hkActions});

	let center: React.ReactNode;
	if (boot.kind === "loading") {
		center = <div className="whiteBox">{__("Loading, please wait...")}</div>;
	} else if (boot.kind === "error") {
		center = (
			<div className="whiteBox">
				{__("Error")}: {boot.message}
			</div>
		);
	} else {
		center = <HeadlinesFrame ctrl={headlines} />;
	}

	if (view === "prefs")
		return (
			<>
				<Notify />
				<PrefsView onExit={() => setView("index")} onTheme={setLiveTheme} />
			</>
		);

	return (
		<>
			<Notify />
			<div id="main" className="main">
				<Toolbar
				onAction={onAction}
				pluginButtons={toolbarPlugins}
				center={
					boot.kind === "ready" ? (
						<>
							<HeadlinesToolbarSection ctrl={headlines} />
							<HeadlinesToolbarForm ctrl={headlines} />
						</>
					) : undefined
				}
			/>
				<div className="body">
					<div id="feeds-holder" className="feedsHolder">
						{boot.kind === "loading" && (
							<div className="treeLoading">{__("Loading, please wait...")}</div>
						)}
						{boot.kind === "ready" && (
							<FeedTree
								doc={boot.doc}
								expanded={expanded}
								selected={selected}
								onToggle={toggle}
								onSelect={select}
								onNewCounters={onNewCounters}
								onEditFeed={(id) => setDialog({kind: "edit", feedId: id})}
							/>
						)}
						{boot.kind === "error" && (
							<div className="treeLoading">
								{__("Error")}: {boot.message}
							</div>
						)}
					</div>
					<div className="contentWrap">{center}</div>
				</div>
			</div>
			{dialog?.kind === "subscribe" && (
				<SubscribeDialog onClose={() => setDialog(null)} onSubscribed={() => loadTree()} />
			)}
			{dialog?.kind === "edit" && (
				<EditFeedDialog
					feedId={dialog.feedId}
					onClose={() => setDialog(null)}
					onSaved={() => loadTree()}
					onUnsubscribed={() => {
						setSelected({feed: FEED.FRESH, is_cat: false});
						loadTree();
					}}
				/>
			)}
			{dialog?.kind === "search" && (
				<SearchDialog
					onClose={() => setDialog(null)}
					current={search}
					placeholder={`${__("Search %s...").replace("%s", selected ? findName(bootDoc ?? {identifier: "id", items: []}, selected.feed) : "")}`}
					onSearch={setSearch}
				/>
			)}
			{dialog?.kind === "filter" && (
				<FilterFeedsDialog
					onClose={() => setDialog(null)}
					current={filter}
					onFilter={(q) => {
						setFilter(q);
						loadTree(q);
					}}
				/>
			)}
			{dialog?.kind === "hkhelp" && <HotkeyHelpDialog onClose={() => setDialog(null)} />}
			<PluginDialogs
				dialog={pluginDialog}
				onClose={() => setPluginDialog(null)}
				onNoteSaved={onNoteSaved}
				onShareChanged={() => {}}
			/>
			{cmdline && <div id="cmdline">{cmdline}</div>}
		</>
	);
}


