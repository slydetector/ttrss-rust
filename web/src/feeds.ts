/**
 * Feed tree data model — mirrors the `Pref_Feeds::getfeedtree` (mode 2)
 * response (tt-rss/classes/Pref_Feeds.php::_makefeedtree) and the counter
 * merge of Feeds.parseCounters (tt-rss/js/Feeds.js).
 */

export type NodeType = "feed" | "category";

export interface FeedNode {
	id: string; // "FEED:<bare_id>" | "CAT:<bare_id>"
	bare_id: number;
	name: string;
	type: NodeType;
	unread: number; // feeds: count; categories: -1 until counters arrive
	items?: FeedNode[]; // categories only
	icon?: string; // relative to the docroot root (needs ../ from the app)
	error?: string;
	updated?: string;
	auxcounter: number;
	markedcounter: number;
	publishedcounter: number;
	updates_disabled?: number;
}

/** Special feed ids (tt-rss/js/Feeds.js constants). */
export const FEED = {
	ARCHIVED: 0,
	STARRED: -1,
	PUBLISHED: -2,
	FRESH: -3,
	ALL: -4,
	RECENTLY_READ: -6,
	ERROR: -7,
} as const;

export const CATEGORY = {
	UNCATEGORIZED: 0,
	SPECIAL: -1,
	LABELS: -2,
	ALL: -4,
} as const;

export interface CounterEntry {
	id: string | number;
	kind?: string; // "cat" for category counters
	counter: number;
	auxcounter?: number;
	markedcounter?: number;
	publishedcounter?: number;
	error?: string;
	updated?: string;
}

const rootOf = (id: string): "FEED" | "CAT" => (id.startsWith("CAT:") ? "CAT" : "FEED");

/** Normalize a getfeedtree doc: the reference omits `type` on regular
    feeds (the classic derives the kind from the id prefix) — fill it in. */
export function normalizeDoc(doc: FeedTreeDoc): FeedTreeDoc {
	const fix = (n: FeedNode) => {
		n.type = n.id.startsWith("CAT:") ? "category" : "feed";
		n.items?.forEach(fix);
	};
	doc.items.forEach(fix);
	return doc;
}

/** Walk the tree, invoking f for every node. */
function walk(node: FeedNode, f: (n: FeedNode) => void, depth = 0): void {
	f(node);
	if (node.items && depth < 16) for (const c of node.items) walk(c, f, depth + 1);
}

/** The getfeedtree response is an ItemFileWriteStore document:
    `{identifier: "id", items: [top-level categories or feeds]}`. */
export interface FeedTreeDoc {
	identifier: string;
	items: FeedNode[];
}

/** Find a node by its tree id ("FEED:3" / "CAT:5"). */
export function findNode(doc: FeedTreeDoc, id: string): FeedNode | null {
	let found: FeedNode | null = null;
	for (const n of doc.items) {
		walk(n, (m) => {
			if (m.id === id) found = m;
		});
	}
	return found;
}

/** Apply getAllCounters entries onto the tree (Feeds.parseCounters core). */
export function applyCounters(doc: FeedTreeDoc, counters: CounterEntry[]): void {
	for (const e of counters) {
		if (e.id === "global-unread" || e.id === "subscribed-feeds") continue;
		const isCat = e.kind === "cat";
		const node = findNode(doc, `${isCat ? "CAT" : "FEED"}:${e.id}`);
		if (!node) continue;
		node.unread = e.counter;
		if (e.auxcounter !== undefined) node.auxcounter = e.auxcounter;
		if (e.markedcounter !== undefined) node.markedcounter = e.markedcounter;
		if (e.publishedcounter !== undefined) node.publishedcounter = e.publishedcounter;
		if (!isCat) {
			if (e.error !== undefined) node.error = e.error;
			if (e.updated !== undefined) node.updated = e.updated;
		}
	}
}

/** The classic tree persists expanded node ids under the "feedTree" key. */
const EXPANDED_KEY = "feedTree";

export function loadExpanded(): Set<string> {
	try {
		const raw = localStorage.getItem(EXPANDED_KEY);
		return new Set(raw ? raw.split(",").filter(Boolean) : []);
	} catch {
		return new Set();
	}
}

export function saveExpanded(expanded: Set<string>): void {
	try {
		localStorage.setItem(EXPANDED_KEY, [...expanded].join(","));
	} catch {
		/* private mode */
	}
}

export type Selection = {feed: number; is_cat: boolean} | null;

/** The node's row CSS classes (FeedTree.getRowClass, dijit class names kept
    so the ported theme CSS targets the same selectors). */
export function rowClasses(n: FeedNode): string[] {
	const c = ["feedTreeRow"];
	if (n.type === "category") c.push("Is_Cat");
	else c.push("Is_Feed");
	if (n.type === "feed" && n.error) c.push("Error");
	if (n.unread > 0) c.push("Unread");
	if (n.auxcounter > 0) c.push("Has_Aux");
	if (n.markedcounter > 0) c.push("Has_Marked");
	if (n.publishedcounter > 0) c.push("Has_Published");
	if (n.updates_disabled) c.push("UpdatesDisabled");
	if (n.type === "feed" && (n.bare_id < 0 && n.bare_id > -10 || n.bare_id === FEED.ARCHIVED))
		c.push("Special");
	if (n.type === "category" && n.bare_id === CATEGORY.SPECIAL) c.push("AlwaysVisible");
	return c;
}

/** The tooltip (FeedTree.getTooltip: "updated - error"). */
export function tooltip(n: FeedNode): string {
	return [n.updated, n.error].filter((x) => x && x !== "").join(" - ");
}

/** Icons: material names pass through; docroot-relative paths need ../
    (the app lives one level below the root); absolute URLs pass through. */
export function iconSrc(icon: string): string {
	if (icon.startsWith("http://") || icon.startsWith("https://")) return icon;
	return icon.includes("/") ? `../${icon}` : icon;
}

export {rootOf};
