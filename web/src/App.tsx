/**
 * Phase 1 shell: toolbar + feed tree (leading pane) + placeholder center
 * pane. Layout mirrors the classic BorderContainer shell (index.php).
 */
import {useCallback, useEffect, useState} from "react";
import {initCsrf, rpc} from "./api";
import type {FeedNode, FeedTreeDoc, Selection} from "./feeds";
import {applyCounters, loadExpanded, normalizeDoc, saveExpanded, FEED} from "./feeds";
import {FeedTree} from "./components/FeedTree";
import {Toolbar} from "./components/Toolbar";
import {Notify, notify} from "./notify";
import {__} from "./i18n";

type Boot =
	| {kind: "loading"}
	| {kind: "ready"; doc: FeedTreeDoc}
	| {kind: "error"; message: string};

export default function App() {
	const [boot, setBoot] = useState<Boot>({kind: "loading"});
	const [expanded, setExpanded] = useState<Set<string>>(() => loadExpanded());
	const [selected, setSelected] = useState<Selection>({feed: FEED.FRESH, is_cat: false});

	const loadTree = useCallback(async () => {
		try {
			const doc = normalizeDoc(await rpc<FeedTreeDoc>("Pref_Feeds", "getfeedtree", {mode: 2}));
			setBoot({kind: "ready", doc});
		} catch (e) {
			setBoot({kind: "error", message: String(e)});
		}
	}, []);

	const refreshCounters = useCallback((doc: FeedTreeDoc, counters: Parameters<typeof applyCounters>[1]) => {
		applyCounters(doc, counters);
		// Re-render with the mutated tree (a new reference).
		setBoot({kind: "ready", doc: {...doc}});
	}, []);

	const loadCounters = useCallback(async (doc: FeedTreeDoc) => {
		try {
			const data = await rpc<{counters: Parameters<typeof applyCounters>[1]}>(
				"RPC",
				"getAllCounters",
				{feed_id_count: -1, label_id_count: -1},
			);
			refreshCounters(doc, data.counters);
		} catch {
			/* counters are cosmetic; the tree already carries initial values */
		}
	}, [refreshCounters]);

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
			} catch (e) {
				setBoot({kind: "error", message: String(e)});
			}
		})();
	}, [loadTree]);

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

	const onAction = (action: string) => {
		if (action === "qmcLogout") {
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
		notify(`${action}: ${__("implemented in a later phase")}`, 1);
	};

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
		const sel = selected
			? findName(boot.doc, `${selected.is_cat ? "CAT" : "FEED"}:${selected.feed}`)
			: null;
		center = (
			<div className="centerPane">
				<div className="whiteBox">
					<strong>{sel ?? __("Feeds")}</strong>
					<div className="centerHint">{__("Headlines arrive in phase 2.")}</div>
				</div>
			</div>
		);
	}

	return (
		<>
			<Notify />
			<div id="main" className="main">
				<Toolbar onAction={onAction} />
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
		</>
	);
}

function findName(doc: FeedTreeDoc, id: string): string | null {
	let found: string | null = null;
	const walk = (n: FeedNode) => {
		if (n.id === id) found = n.name;
		n.items?.forEach(walk);
	};
	doc.items.forEach(walk);
	return found;
}
