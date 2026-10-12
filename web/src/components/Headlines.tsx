/**
 * The headlines list — a React port of the classic article pane
 * (tt-rss/js/Headlines.js: render/onLoaded/click/scrollHandler +
 * tt-rss/js/Feeds.js:open for the view query).
 *
 * Combined display mode (CDM) only — the classic's default
 * (COMBINED_DISPLAY_MODE defaults to true; the three-panel `.hl` rows are a
 * legacy view the classic still ships but the CDM replaces).
 *
 * Row DOM keeps the classic class names (`.cdm`, `.header`, `.Unread`,
 * `.active`, `.Selected`, `.marked`, `.published`) so the ported theme CSS
 * (phase 5) targets the same selectors.
 */
import {useCallback, useEffect, useMemo, useRef, useState} from "react";
import type {CounterEntry, Selection} from "../feeds";
import {FEED} from "../feeds";
import type {ArticleView, HeadlinesToolbar} from "../articles";
import {viewHeadlines, catchupSelected, markSelected, publishSelected, deleteArticles, type CMode} from "../articles";
import {rpc} from "../api";
import {notify, NOTIFY_ERROR} from "../notify";
import {__, ngettext} from "../i18n";
import {NoteBlock, muteArticleVideos, shortenExpandedRow} from "../plugins";

const PAGE_LIMIT = 30; // Prefs::_DEFAULT_VIEW_LIMIT

interface Buffer {
	articles: ArticleView[];
	first_id: number;
	count: number;
	toolbar: HeadlinesToolbar | null;
	empty_html: string | null; // server "no articles" box
	cdm_expanded: boolean;
}

interface Props {
	selected: Selection;
	/** counters callback — the reply of catchupFeed carries fresh counters */
	onNewCounters: (counters: CounterEntry[]) => void;
	/** select a feed (row's feed icon / feed-title links) */
	openFeed: (feed: number) => void;
	/** refresh the tree counters (after batch article ops) */
	refreshCounters: () => void;
	/** gate: only load once the csrf bootstrap has completed */
	enabled: boolean;
	/* an active search (the classic's Feeds._search_query) */
	search: {query: string; search_language: string} | null;
	/* the classic's cancelSearch — App clears the query, the view re-runs */
	cancelSearch: () => void;
	/* the note plugin's edit-dialog opener (null when disabled) */
	onEditNote: ((id: number) => void) | null;
}

/** The select-articles dropdown actions (renderToolbar's switch), batch
    ops over the effective selection. */
function useSelActions(args: {
	ids: number[];
	all: number[];
	unread: number[];
	buf: Buffer | null;
	selectedIds: Set<number>;
	setSelectedIds: React.Dispatch<React.SetStateAction<Set<number>>>;
	applySel: (ids: number[], which: 0 | 1 | 2, cmode: CMode, patch: (a: ArticleView) => ArticleView) => void;
	refreshCounters: () => void;
	load: (opts?: {skip?: number; append?: boolean; force?: boolean}) => Promise<void>;
}) {
	const {ids, all, unread, buf, selectedIds, setSelectedIds, applySel, refreshCounters, load} = args;
	return useMemo(
		() => ({
			selectAll: () => setSelectedIds(new Set(all)),
			selectUnread: () => setSelectedIds(new Set(unread)),
			selectInvert: () => setSelectedIds(new Set(all.filter((i) => !selectedIds.has(i)))),
			selectNone: () => setSelectedIds(new Set()),
			openInNewWindow: () =>
				ids.forEach((id) => {
					const a = buf?.articles.find((x) => x.id === id);
					if (a) window.open(a.link, "_blank", "noopener,noreferrer");
				}),
			toggleUnread: () => applySel(ids, 0, 2, (a) => ({...a, unread: !a.unread})),
			toggleMarked: () => applySel(ids, 1, 2, (a) => ({...a, marked: !a.marked})),
			togglePublished: () => applySel(ids, 2, 2, (a) => ({...a, published: !a.published})),
			catchupSelection: () => applySel(ids, 0, 0, (a) => ({...a, unread: false})),
			deleteSelection: () => {
				void deleteArticles(ids)
					.then(() => {
						refreshCounters();
						load({force: false});
					})
					.catch((e) => notify(String(e), NOTIFY_ERROR));
			},
		}),
		[ids, all, unread, buf, selectedIds, setSelectedIds, applySel, refreshCounters, load],
	);
}

/* ------------------------------ the state ------------------------------- */

export interface HeadlinesCtrl {
	frameRef: React.RefObject<HTMLDivElement | null>;
	tb: HeadlinesToolbar | null;
	loading: boolean;
	hasBuffer: boolean;
	empty_html: string | null;
	articles: ArticleView[];
	cdmExpanded: boolean;
	error: string | null;
	viewMode: string;
	orderBy: string;
	setViewMode: (v: string) => void;
	setOrderBy: (v: string) => void;
	catchupCurrent: (mode: string) => void;
	selCount: number;
	isArchive: boolean;
	search: {query: string; search_language: string} | null;
	cancelSearch: () => void;
	selActions: ReturnType<typeof useSelActions>;
	onScroll: () => void;
	onHeaderClick: (a: ArticleView) => void;
	onBodyClick: (a: ArticleView) => void;
	onCollapse: () => void;
	onToggleMark: (a: ArticleView) => void;
	onTogglePub: (a: ArticleView) => void;
	onToggleSelect: (a: ArticleView) => void;
	onOpenFeed: (feed: number) => void;
	/** Open the note plugin's edit dialog (null when the plugin is
	    disabled — the row's note block is then inert, like the classic). */
	onEditNote: ((id: number) => void) | null;
	/** The view toolbar's HOOK_MAIN_TOOLBAR_BUTTON plugins' buttons
	    (rendered in the app's main toolbar). */
	pluginButtons: string;
	/** Patch one row's local state (the note plugin's in-place note update). */
	patchArticle: (id: number, patch: (a: ArticleView) => ArticleView) => void;
	activeId: number | null;
	selectedIds: Set<number>;
}

/** All headlines state/actions, shared between the toolbar section and
    the article frame (the classic splits these across App/Feeds/Headlines
    globals). */
export function useHeadlines({selected, onNewCounters, openFeed, refreshCounters, enabled, search, cancelSearch, onEditNote}: Props): HeadlinesCtrl {
	const [buf, setBuf] = useState<Buffer | null>(null);
	const [loading, setLoading] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [viewMode, setViewMode] = useState("adaptive");
	const [orderBy, setOrderBy] = useState("default");
	const [activeId, setActiveId] = useState<number | null>(null);
	const [selectedIds, setSelectedIds] = useState<Set<number>>(new Set());

	const frameRef = useRef<HTMLDivElement | null>(null);
	const seqRef = useRef(0);
	const prevSelection = useRef<Selection | null>(null);
	const inflightRef = useRef(false);
	const firstIdRef = useRef(0);

	/** The classic's Feeds.open core (view query + reply application). */
	const load = useCallback(
		async (opts: {skip?: number; append?: boolean; force?: boolean} = {}) => {
			if (!selected) return;
			const seq = ++seqRef.current;
			setLoading(true);
			setError(null);
			try {
				// Feeds.open: m=ForceUpdate only on a plain re-open of the same feed.
				const m =
					!opts.append && !selected.is_cat && opts.force !== false &&
					prevSelection.current &&
					prevSelection.current.feed === selected.feed &&
					prevSelection.current.is_cat === selected.is_cat
						? "ForceUpdate"
						: undefined;

				const reply = await viewHeadlines({
					feed: selected.feed,
					cat: selected.is_cat,
					view_mode: viewMode,
					order_by: orderBy,
					query: search?.query,
					search_language: search?.search_language,
					skip: opts.skip ?? 0,
					fid: opts.append ? buf?.first_id : undefined,
					m,
				});
				if (seq !== seqRef.current) return; // stale

				const content = reply.headlines.content;
				const toolbar =
					typeof reply.headlines.toolbar === "object" ? reply.headlines.toolbar : null;
	
				setBuf((prev) => {
					const base: Buffer = prev ?? {
						articles: [],
						first_id: 0,
						count: 0,
						toolbar: null,
						empty_html: null,
						cdm_expanded: true,
					};
					firstIdRef.current = reply.headlines.first_id;
					if (typeof content === "string")
						return {
							...base,
							articles: [],
							empty_html: content,
							toolbar,
							cdm_expanded: reply["runtime-info"].cdm_expanded,
						};
					return {
						...base,
						articles: opts.append ? [...base.articles, ...content] : content,
						first_id: reply.headlines.first_id,
						count: reply["headlines-info"].count,
						empty_html: null,
						toolbar,
						cdm_expanded: reply["runtime-info"].cdm_expanded,
					};
				});

				if (!opts.append) {
					// onLoaded: scroll to top, clear article state
					setActiveId(null);
					setSelectedIds(new Set());
					frameRef.current?.scrollTo({top: 0});
				}
			} catch (e) {
				if (seq === seqRef.current) setError(String(e));
			} finally {
				if (seq === seqRef.current) {
					setLoading(false);
					inflightRef.current = false;
				}
			}
		},
		[selected, viewMode, orderBy, search],
	);

	// selection change → fresh load (only once the csrf bootstrap is done)
	useEffect(() => {
		if (!enabled) return;
		load({});
		prevSelection.current = selected;
	}, [selected, load, enabled]);

	// view mode / sort change → the classic's reloadCurrent('') (no ForceUpdate)
	const reloadPlain = useCallback(() => {
		load({force: false});
	}, [load]);
	useEffect(() => {
		if (prevSelection.current) reloadPlain();
		// eslint-disable-next-line react-hooks/exhaustive-deps
	}, [viewMode, orderBy]);

	const cdmExpanded = buf?.cdm_expanded ?? true;

	/** Infinite scroll — Headlines.scrollHandler + loadMore core. */
	const onScroll = useCallback(() => {
		const el = frameRef.current;
		if (!el || loading || inflightRef.current || !buf || error) return;
		if (buf.articles.length < PAGE_LIMIT) return; // infscroll_disabled
		const nearBottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 300;
		if (!nearBottom) return;
		// loadMore: the unread/adaptive modes offset by unread-in-buffer
		let offset = buf.articles.length;
		if (viewMode === "unread") {
			offset = buf.articles.filter((a) => a.unread).length;
		} else if (viewMode === "adaptive") {
			offset = buf.articles.some((a) => a.unread)
				? buf.articles.filter((a) => a.unread).length
				: buf.articles.length;
		}
		inflightRef.current = true;
		void load({skip: offset, append: true, force: false});
	}, [loading, buf, error, viewMode, load]);

	/** Mark-as-read (cmode 0) — the classic's per-article catchup. */
	const markRead = useCallback(
		(ids: number[]) => {
			void catchupSelected(ids, 0)
				.then(() =>
					setBuf((p) =>
						p
							? {...p, articles: p.articles.map((a) => (ids.includes(a.id) ? {...a, unread: false} : a))}
							: p,
					),
				)
				.catch((e) => notify(String(e), NOTIFY_ERROR))
				.finally(() => refreshCounters());
		},
		[refreshCounters],
	);

	/** Headlines.click (CDM branch). */
	const onHeaderClick = useCallback(
		(a: ArticleView) => {
			if (activeId !== a.id) {
				setActiveId(a.id);
				setSelectedIds(new Set());
				if (cdmExpanded) {
					// clicking a title: mark read + open the original
					if (a.unread) markRead([a.id]);
					window.open(a.link, "_blank", "noopener,noreferrer");
				} else {
					// expandable mode: move the row to the top of the frame
					const row = frameRef.current?.querySelector(`#RROW-${a.id}`) as HTMLElement | null;
					row?.scrollIntoView({block: "start"});
				}
			} else {
				window.open(a.link, "_blank", "noopener,noreferrer");
			}
		},
		[activeId, cdmExpanded, markRead],
	);

	const onBodyClick = useCallback(
		(a: ArticleView) => {
			// already active (expandable mode: content visible) → reading
			if (activeId === a.id && a.unread) markRead([a.id]);
		},
		[activeId, markRead],
	);

	const onCollapse = useCallback(() => {
		setActiveId(null);
	}, []);

	/** Patch one row's local state (the note plugin's save updates the
	    row's note in place, like the classic's note.js). */
	const patchArticle = useCallback(
		(id: number, patch: (a: ArticleView) => ArticleView) => {
			setBuf((p) =>
				p ? {...p, articles: p.articles.map((x) => (x.id === id ? patch(x) : x))} : p,
			);
		},
		[],
	);

	const toggleMark = useCallback(
		(a: ArticleView) => {
			const cmode: CMode = a.marked ? 0 : 1;
			void markSelected([a.id], cmode)
				.then(() =>
					setBuf((p) =>
						p
							? {...p, articles: p.articles.map((x) => (x.id === a.id ? {...x, marked: !x.marked} : x))}
							: p,
					),
				)
				.catch((e) => notify(String(e), NOTIFY_ERROR))
				.finally(() => refreshCounters());
		},
		[refreshCounters],
	);

	const togglePub = useCallback(
		(a: ArticleView) => {
			const cmode: CMode = a.published ? 0 : 1;
			void publishSelected([a.id], cmode)
				.then(() =>
					setBuf((p) =>
						p
							? {...p, articles: p.articles.map((x) => (x.id === a.id ? {...x, published: !x.published} : x))}
							: p,
					),
				)
				.catch((e) => notify(String(e), NOTIFY_ERROR))
				.finally(() => refreshCounters());
		},
		[refreshCounters],
	);

	/** Headlines.getSelected — the active article counts as selected. */
	const effectiveSelection = useMemo(() => {
		const s = new Set(selectedIds);
		if (activeId !== null) s.add(activeId);
		return s;
	}, [selectedIds, activeId]);

	/** Batch op over ids: which RPC (0 catchup / 1 mark / 2 publish) + cmode. */
	const applySel = useCallback(
		(ids: number[], which: 0 | 1 | 2, cmode: CMode, patch: (a: ArticleView) => ArticleView) => {
			const p =
				which === 0
					? catchupSelected(ids, cmode)
					: which === 1
						? markSelected(ids, cmode)
						: publishSelected(ids, cmode);
			void p
				.then(() => setBuf((p) => (p ? {...p, articles: p.articles.map(patch)} : p)))
				.catch((e) => notify(String(e), NOTIFY_ERROR))
				.finally(() => refreshCounters());
		},
		[refreshCounters],
	);

	/* ---- select-articles dropdown actions (renderToolbar switch) ---- */

	const selActions = useSelActions({
		ids: [...effectiveSelection],
		all: (buf?.articles ?? []).map((a) => a.id),
		unread: (buf?.articles ?? []).filter((a) => a.unread).map((a) => a.id),
		buf,
		selectedIds,
		setSelectedIds,
		applySel,
		refreshCounters,
		load,
	});

	/** The toolbar's catchup dropdown (main-catchup-dropdown). */
	const catchupCurrent = useCallback(
		(mode: string) => {
			if (!selected) return;
			void rpc<{counters: CounterEntry[]}>("RPC", "catchupFeed", {
				feed_id: selected.feed,
				is_cat: selected.is_cat,
				mode,
			})
				.then((d) => {
					onNewCounters(d.counters);
					load({force: false});
				})
				.catch((e) => notify(String(e), NOTIFY_ERROR));
		},
		[selected, onNewCounters, load],
	);

	const tb = buf?.toolbar ?? null;
	const selCount = effectiveSelection.size;
	const isArchive = !!selected && selected.feed === FEED.ARCHIVED && !selected.is_cat;

	const onToggleSelect = useCallback((a: ArticleView) => {
		setSelectedIds((prev) => {
			const next = new Set(prev);
			if (next.has(a.id)) next.delete(a.id);
			else next.add(a.id);
			return next;
		});
	}, []);

	return {
		frameRef,
		tb,
		loading,
		hasBuffer: !!buf,
		empty_html: buf?.empty_html ?? null,
		articles: buf?.articles ?? [],
		cdmExpanded,
		error,
		viewMode,
		orderBy,
		setViewMode,
		setOrderBy,
		catchupCurrent,
		selCount,
		isArchive,
		search,
		cancelSearch,
		selActions,
		onScroll,
		onHeaderClick,
		onBodyClick,
		onCollapse,
		onToggleMark: toggleMark,
		onTogglePub: togglePub,
		onToggleSelect,
		onOpenFeed: openFeed,
		onEditNote,
		pluginButtons: tb?.plugin_buttons ?? "",
		patchArticle,
		activeId,
		selectedIds: effectiveSelection,
	};
}

/* --------------------------- toolbar sections --------------------------- */

/** The classic's `#toolbar-headlines` (index.php order 10): the feed title,
    site link, error icon, selected-prompt and the select-articles dropdown. */
export function HeadlinesToolbarSection({ctrl}: {ctrl: HeadlinesCtrl}) {
	const tb = ctrl.tb;
	return (
		<div id="toolbar-headlines" className="toolbarHeadlines">
			<span className="left">
				{tb && (
					<>
						{tb.site_url ? (
							<a
								className="feed_title"
								target="_blank"
								rel="noopener noreferrer"
								href={tb.site_url}
								title={tb.last_updated}
							>
								{tb.title}
							</a>
						) : (
							<span className="feed_title">{tb.title}</span>
						)}
						{tb.error && (
							<i className="material-icons icon-error" title={tb.error}>
								error
							</i>
						)}
					</>
				)}
				{ctrl.search && (
					<span className="searchChip">
						{__("Search results")}
						<a className="linkBtn" onClick={ctrl.cancelSearch}>
							{__("Cancel search")}
						</a>
					</span>
				)}
				{ctrl.loading && !ctrl.hasBuffer && <span className="thLoading">…</span>}
			</span>
			<span className="right">
				{ctrl.selCount > 0 && (
					<span id="selected_prompt">
						{ngettext("%d article selected", "%d articles selected", ctrl.selCount).replace(
							"%d",
							String(ctrl.selCount),
						)}
					</span>
				)}
				<select
					className="select-articles-dropdown"
					title={__("Show articles")}
					defaultValue=""
					onChange={(e) => {
						const v = e.target.value;
						e.target.value = "";
						switch (v) {
							case "headlines_select_all": ctrl.selActions.selectAll(); break;
							case "headlines_select_unread": ctrl.selActions.selectUnread(); break;
							case "headlines_select_invert": ctrl.selActions.selectInvert(); break;
							case "headlines_select_none": ctrl.selActions.selectNone(); break;
							case "article_selectionOpenInNewWindow": ctrl.selActions.openInNewWindow(); break;
							case "headlines_selectionToggleUnread": ctrl.selActions.toggleUnread(); break;
							case "headlines_selectionToggleMarked": ctrl.selActions.toggleMarked(); break;
							case "headlines_selectionTogglePublished": ctrl.selActions.togglePublished(); break;
							case "headlines_catchupSelection": ctrl.selActions.catchupSelection(); break;
							case "headlines_deleteSelection": ctrl.selActions.deleteSelection(); break;
						}
					}}
				>
					<option value="" disabled={ctrl.selCount === 0}>
						{__("Select...")}
					</option>
					<option value="headlines_select_all">{__("All")}</option>
					<option value="headlines_select_unread">{__("Unread")}</option>
					<option value="headlines_select_invert">{__("Invert")}</option>
					<option value="headlines_select_none">{__("None")}</option>
					<option></option>
					<option value="article_selectionOpenInNewWindow">{__("Open original article")}</option>
					<option></option>
					<option value="headlines_selectionToggleUnread">{__("Toggle unread")}</option>
					<option value="headlines_selectionToggleMarked">{__("Toggle starred")}</option>
					<option value="headlines_selectionTogglePublished">{__("Toggle published")}</option>
					<option></option>
					<option value="headlines_catchupSelection">{__("Mark as read")}</option>
					{ctrl.isArchive && (
						<>
							<option></option>
							<option value="headlines_deleteSelection" className="text-error">
								{__("Delete permanently")}
							</option>
						</>
					)}
				</select>
			</span>
		</div>
	);
}

/** The classic's `#toolbar-main` form (index.php order 20): view mode,
    sort order and the catchup dropdown. */
export function HeadlinesToolbarForm({ctrl}: {ctrl: HeadlinesCtrl}) {
	return (
		<div id="toolbar-main" className="toolbarMain">
			<select title={__("Show articles")} value={ctrl.viewMode} onChange={(e) => ctrl.setViewMode(e.target.value)}>
				<option value="adaptive">{__("Adaptive")}</option>
				<option value="all_articles">{__("All Articles")}</option>
				<option value="marked">{__("Starred")}</option>
				<option value="published">{__("Published")}</option>
				<option value="unread">{__("Unread")}</option>
				<option value="has_note">{__("With Note")}</option>
			</select>
			<select title={__("Sort articles")} value={ctrl.orderBy} onChange={(e) => ctrl.setOrderBy(e.target.value)}>
				<option value="default">{__("Default")}</option>
				<option value="feed_dates">{__("Newest first")}</option>
				<option value="date_reverse">{__("Oldest first")}</option>
				<option value="title">{__("Title")}</option>
			</select>
			<select
				className="catchup-button"
				title={__("Mark as read")}
				defaultValue=""
				onChange={(e) => {
					const v = e.target.value;
					e.target.value = "";
					ctrl.catchupCurrent(v);
				}}
			>
				<option value="">{__("Mark as read")}</option>
				<option value="1day">{__("Older than one day")}</option>
				<option value="1week">{__("Older than one week")}</option>
				<option value="2week">{__("Older than two weeks")}</option>
			</select>
		</div>
	);
}

/* ------------------------------- the list ------------------------------- */

/** The classic's `#headlines-frame` — the scrollable article list. */
export function HeadlinesFrame({ctrl}: {ctrl: HeadlinesCtrl}) {
	// The article-rendered hook passes (the classic's HOOK_ARTICLE_RENDERED
	// _CDM chain): mute videos (af_zz_vidmute) + shorten over-long content
	// (shorten_expanded) after each render.
	useEffect(() => {
		const frame = ctrl.frameRef.current;
		muteArticleVideos(frame);
		frame?.querySelectorAll<HTMLElement>(".cdm").forEach(shortenExpandedRow);
	}, [ctrl.articles, ctrl.frameRef]);

	return (
		<div id="headlines-frame" ref={ctrl.frameRef} className="headlinesFrame" onScroll={ctrl.onScroll}>
			{ctrl.error && <div className="whiteBox">{__("Error")}: {ctrl.error}</div>}
			{ctrl.empty_html && (
				<div className="hlEmpty" dangerouslySetInnerHTML={{__html: ctrl.empty_html}} />
			)}
			{ctrl.articles.map((a) => (
				<Row
					key={a.id}
					a={a}
					cdmExpanded={ctrl.cdmExpanded}
					active={ctrl.activeId === a.id}
					selected={ctrl.selectedIds.has(a.id)}
					onHeaderClick={() => ctrl.onHeaderClick(a)}
					onBodyClick={() => ctrl.onBodyClick(a)}
					onCollapse={() => ctrl.onCollapse()}
					onToggleMark={() => ctrl.onToggleMark(a)}
					onTogglePub={() => ctrl.onTogglePub(a)}
					onToggleSelect={() => ctrl.onToggleSelect(a)}
					onOpenFeed={() => ctrl.onOpenFeed(a.feed_id)}
					onEditNote={ctrl.onEditNote}
				/>
			))}
			{ctrl.articles.length === 0 && !ctrl.empty_html && !ctrl.loading && !ctrl.error && (
				<div className="whiteBox">{__("No articles found to display.")}</div>
			)}
			{ctrl.loading && <div className="hlLoading">{__("Loading, please wait...")}</div>}
			<div id="headlines-spacer" />
		</div>
	);
}

/* --------------------------------- row ---------------------------------- */

interface RowProps {
	a: ArticleView;
	cdmExpanded: boolean;
	active: boolean;
	selected: boolean;
	onHeaderClick: () => void;
	onBodyClick: () => void;
	onCollapse: () => void;
	onToggleMark: () => void;
	onTogglePub: () => void;
	onToggleSelect: () => void;
	onOpenFeed: () => void;
	onEditNote: ((id: number) => void) | null;
}

function Row({
	a,
	cdmExpanded,
	active,
	selected,
	onHeaderClick,
	onBodyClick,
	onCollapse,
	onToggleMark,
	onTogglePub,
	onToggleSelect,
	onOpenFeed,
	onEditNote,
}: RowProps) {
	const cls = [
		"cdm",
		cdmExpanded ? "expanded" : "expandable",
		a.unread && "Unread",
		a.marked && "marked",
		a.published && "published",
		active && "active",
		selected && "Selected",
	].filter(Boolean) as string[];

	return (
		<div
			id={`RROW-${a.id}`}
			className={cls.join(" ")}
			data-article-id={a.id}
			data-orig-feed-id={a.feed_id}
			data-score={a.score}
		>
			<div className="header-sticky-guard"></div>
			<div className="header">
				<div className="left">
					<input
						type="checkbox"
						className="rchk"
						checked={selected}
						onClick={(e) => e.stopPropagation()}
						onChange={onToggleSelect}
					/>
					<i
						className="material-icons marked-pic"
						title={__("Toggle starred")}
						onClick={(e) => {
							e.stopPropagation();
							onToggleMark();
						}}
					>
						star
					</i>
					<i
						className="material-icons pub-pic"
						title={__("Toggle published")}
						onClick={(e) => {
							e.stopPropagation();
							onTogglePub();
						}}
					>
						rss_feed
					</i>
				</div>

				<span className="titleWrap" onClick={onHeaderClick}>
					<a
						className="title"
						title={a.title}
						target="_blank"
						rel="noopener noreferrer"
						href={a.link}
						onClick={(e) => e.stopPropagation()}
					>
						{a.title}
					</a>
					<span className="author">{a.author}</span>
					{!cdmExpanded && (
						<>
							<span className="collapse" onClick={(e) => {
								e.stopPropagation();
								onCollapse();
							}} title={__("Collapse article")}>
								<i className="material-icons">remove_circle</i>
							</span>
							<span className="excerpt">{a.content_preview}</span>
						</>
					)}
				</span>

				<a
					className="feed"
					style={{backgroundColor: a.feed_bg_color}}
					title={__("Open site")}
					target="_blank"
					rel="noopener noreferrer"
					href={a.site_url}
					onClick={(e) => e.stopPropagation()}
				>
					{a.feed_title}
				</a>

				<span className="updated" title={a.imported}>
					{a.updated}
				</span>

				<div className="right">
					<span
						className="icon-feed"
						title={a.feed_title}
						onClick={(e) => {
							e.stopPropagation();
							onOpenFeed();
						}}
					>
						<i className="material-icons icon">rss_feed</i>
					</span>
				</div>
			</div>

			<div className="content" onClick={onBodyClick}>
				<NoteBlock id={a.id} note={a.note} onEdit={onEditNote} />
				<div
					className="content-inner"
					lang={a.lang || "en"}
					dangerouslySetInnerHTML={{__html: a.content}}
				/>
				<div className="footer" onClick={(e) => e.stopPropagation()}>
					<div className="left">
						{a.buttons_left && (
							<span dangerouslySetInnerHTML={{__html: a.buttons_left}} />
						)}
						<i className="material-icons">label_outline</i>
						{a.tags.length > 0 && <span className="tags">{a.tags.join(", ")}</span>}
					</div>
					<div className="right">
						{a.buttons && (
							<span dangerouslySetInnerHTML={{__html: a.buttons}} />
						)}
					</div>
				</div>
			</div>
		</div>
	);
}
