/**
 * Article list data model + RPC wrappers — the `op=Feeds method=view`
 * reply (tt-rss/classes/Feeds.php::view / _format_headlines_list) and the
 * batch article ops (tt-rss/classes/RPC.php).
 */
import {rpc} from "./api";

/** One row of the `headlines.content` array (Feeds.php row fields). */
export interface ArticleView {
	id: number;
	title: string;
	link: string;
	content: string; // sanitized article HTML
	content_preview: string; // "&mdash; …250 chars" or ""
	author: string;
	updated: string; // relative ("2 hours ago")
	updated_long: string; // full local datetime
	imported: string; // "Imported at …" tooltip
	site_url: string;
	feed_id: number;
	feed_title: string;
	feed_bg_color: string; // rgba(…,0.3) badge tint
	unread: boolean;
	marked: boolean;
	published: boolean;
	score: number;
	note: string;
	tags: string[];
	labels: Record<string, string>;
	has_icon: boolean;
	lang?: string;
	num_enclosures: number;
	hide_images: boolean;
	/** The HOOK_ARTICLE_BUTTON plugins' row buttons (note/share/trgm icons,
	    server-rendered `onclick="Plugins.…"`); "" when none active. */
	buttons: string;
	/** The HOOK_ARTICLE_LEFT_BUTTON plugins' buttons (the footer's left). */
	buttons_left: string;
}

export interface HeadlinesToolbar {
	site_url: string;
	title: string;
	error: string;
	last_updated: string;
	/** The HOOK_MAIN_TOOLBAR_BUTTON plugins' toolbar buttons (e.g. the
	    toggle-sidebar chevron), server-rendered. */
	plugin_buttons: string;
}

/** The `Feeds::view` reply shape. */
export interface ViewReply {
	headlines: {
		id: number;
		is_cat: boolean;
		toolbar: HeadlinesToolbar | string; // "" on the error feed
		content: ArticleView[] | string; // HTML string: error / empty-state box
		first_id: number;
		is_vfeed: boolean;
	};
	"headlines-info": {count: number; disable_cache: boolean};
	"runtime-info": {cdm_expanded: boolean; [k: string]: unknown};
}

export interface ViewQuery {
	feed: number;
	cat: boolean;
	view_mode: string;
	order_by: string;
	/** pagination offset (infinite scroll); 0 = fresh load */
	skip?: number;
	/** first_id of the previous buffer (sent with skip > 0) */
	fid?: number;
	/** "ForceUpdate" → bump the feed's last_updated (re-fetch) */
	m?: string;
	/** an active search (Feeds._search_query) */
	query?: string;
	search_language?: string;
}

/** `op=Feeds method=view` — the headlines list. */
export function viewHeadlines(q: ViewQuery): Promise<ViewReply> {
	return rpc<ViewReply>("Feeds", "view", {
		feed: q.feed,
		cat: q.cat,
		view_mode: q.view_mode,
		order_by: q.order_by,
		skip: q.skip ?? 0,
		fid: q.fid,
		m: q.m,
		query: q.query,
		search_language: q.search_language,
	});
}

export type CMode = 0 | 1 | 2; // off/on/toggle

/** `RPC/catchupSelected` — cmode 0 = read, 1 = unread, 2 = toggle. */
export function catchupSelected(ids: number[], cmode: CMode): Promise<unknown> {
	return rpc("RPC", "catchupSelected", {"ids[]": ids.join(","), cmode});
}

/** `RPC/markSelected` — cmode 0 = unmark, 1 = mark, 2 = toggle. */
export function markSelected(ids: number[], cmode: CMode): Promise<unknown> {
	return rpc("RPC", "markSelected", {"ids[]": ids.join(","), cmode});
}

/** `RPC/publishSelected` — cmode 0 = unpublished, 1 = publish, 2 = toggle. */
export function publishSelected(ids: number[], cmode: CMode): Promise<unknown> {
	return rpc("RPC", "publishSelected", {"ids[]": ids.join(","), cmode});
}

/** `RPC/delete` — the classic sends `ids: rows.toString()` (comma list). */
export function deleteArticles(ids: number[]): Promise<unknown> {
	return rpc("RPC", "delete", {ids: ids.join(",")});
}
