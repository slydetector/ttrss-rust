/**
 * The feed tree — a React port of fox.FeedTree (tt-rss/js/FeedTree.js) over
 * the `Pref_Feeds::getfeedtree` (mode 2) JSON. Row structure mirrors the
 * dijit tree rows (counter spans, row classes, data attrs) so the ported
 * theme CSS targets the same selectors.
 *
 * Context menus mirror _initContextMenus: one menu shape per node kind,
 * actions wired to the same RPCs the classic menu uses.
 */
import {createContext, useContext, useEffect, useMemo, useState} from "react";
import type {CounterEntry, FeedNode, FeedTreeDoc, Selection} from "../feeds";
import {rowClasses, tooltip, iconSrc, CATEGORY} from "../feeds";
import {rpc} from "../api";
import {notify, NOTIFY_ERROR} from "../notify";
import {__} from "../i18n";

interface Props {
	doc: FeedTreeDoc;
	expanded: Set<string>;
	selected: Selection;
	onToggle: (id: string) => void;
	onSelect: (feed: number, is_cat: boolean) => void;
	onNewCounters: (counters: CounterEntry[]) => void;
	/** `CommonDialogs.editFeed` — the classic's edit-feed dialog */
	onEditFeed: (feedId: number) => void;
}

interface TreeCtx {
	expanded: Set<string>;
	onToggle: (id: string) => void;
	onSelect: (feed: number, is_cat: boolean) => void;
	openMenu: (e: React.MouseEvent, node: FeedNode) => void;
	onEditFeed: (feedId: number) => void;
}

const Ctx = createContext<TreeCtx | null>(null);

export function FeedTree({doc, expanded, selected, onToggle, onSelect, onNewCounters, onEditFeed}: Props) {
	const [menu, setMenu] = useState<{x: number; y: number; node: FeedNode} | null>(null);

	// Mark as read — the classic's RPC/catchupFeed (tt-rss/js/Feeds.js
	// Feeds.catchupFeed); the reply carries fresh counters.
	const catchup = async (feed: number, is_cat: boolean) => {
		try {
			const data = await rpc<{counters: CounterEntry[]}>("RPC", "catchupFeed", {
				feed_id: feed,
				is_cat,
				mode: "",
			});
			onNewCounters(data.counters);
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		}
	};

	// App.postOpenWindow parity: a form POST in a new tab (the response is
	// the site's URL, followed as a navigation).
	const postOpen = (method: string, feed: number) => {
		const f = document.createElement("form");
		f.method = "post";
		f.action = `../backend.php?op=Feeds&method=${method}`;
		f.target = "_blank";
		const inp = document.createElement("input");
		inp.name = "feed_id";
		inp.value = String(feed);
		f.appendChild(inp);
		document.body.appendChild(f);
		f.submit();
		f.remove();
	};

	const openMenu = (e: React.MouseEvent, node: FeedNode) => {
		e.preventDefault();
		e.stopPropagation();
		setMenu({x: e.clientX, y: e.clientY, node});
	};

	const closeMenu = () => setMenu(null);

	useEffect(() => {
		if (!menu) return;
		const onKey = (e: KeyboardEvent) => {
			if (e.key === "Escape") closeMenu();
		};
		window.addEventListener("keydown", onKey);
		return () => window.removeEventListener("keydown", onKey);
	}, [menu]);

	const ctx = useMemo<TreeCtx>(
		() => ({expanded, onToggle, onSelect, openMenu, onEditFeed}),
		[expanded, onToggle, onSelect, onEditFeed],
	);

	const selectedId = selected
		? `${selected.is_cat ? "CAT" : "FEED"}:${selected.feed}`
		: null;

	return (
		<Ctx.Provider value={ctx}>
			<div id="feedTree" className="feedTree">
				<ul className="feedTreeList">
					{doc.items.map((n) => (
						<li className="feedTreeItem" key={n.id}>
							<Branch node={n} selectedId={selectedId} />
						</li>
					))}
				</ul>
				{menu && (
					<>
						<div className="menuBackdrop" onClick={closeMenu} onContextMenu={(e) => {e.preventDefault(); closeMenu();}} />
						<div className="feedMenu" style={{left: menu.x, top: menu.y}}>
							{menuItems(menu.node, {
								catchup,
								postOpen,
								collapse: () => {
									onToggle(menu.node.id);
									closeMenu();
								},
								close: closeMenu,
								edit: onEditFeed,
							})}
						</div>
					</>
				)}
			</div>
		</Ctx.Provider>
	);
}

function Branch({node, selectedId}: {node: FeedNode; selectedId: string | null}) {
	const ctx = useContext(Ctx)!;
	return (
		<>
			<Row node={node} selectedId={selectedId} />
			{node.items && node.items.length > 0 && ctx.expanded.has(node.id) && (
				<ul className="feedTreeList">
					{node.items.map((c) => (
						<li className="feedTreeItem" key={c.id}>
							<Branch node={c} selectedId={selectedId} />
						</li>
					))}
				</ul>
			)}
		</>
	);
}

function Row({node, selectedId}: {node: FeedNode; selectedId: string | null}) {
	const ctx = useContext(Ctx)!;
	const isCat = node.type === "category";
	const hasChildren = !!(node.items && node.items.length);
	const open = ctx.expanded.has(node.id);
	const cls = rowClasses(node);
	if (node.id === selectedId) cls.push("Selected");
	const tip = tooltip(node);

	const onClick = () => {
		if (isCat && hasChildren) ctx.onToggle(node.id);
		ctx.onSelect(node.bare_id, isCat);
	};

	// The classic: icon names (no "/") are Material Icons glyphs;
	// paths are cached favicon images (docroot-relative → ../).
	const icon = node.icon ? (
		node.icon.includes("/") ? (
			<img
				className="icon"
				src={iconSrc(node.icon)}
				alt=""
				width={16}
				height={16}
				onError={(e) => {
					(e.target as HTMLImageElement).style.visibility = "hidden";
				}}
			/>
		) : (
			<i className="material-icons icon">{node.icon}</i>
		)
	) : null;

	const expando = hasChildren ? (
		<span className={`expando ${open ? "open" : ""}`}>▸</span>
	) : (
		<span className="expando"></span>
	);

	return (
		<div
			className={cls.join(" ")}
			data-feed-id={node.bare_id}
			data-is-cat={String(isCat)}
			onClick={onClick}
			onContextMenu={(e) => ctx.openMenu(e, node)}
			title={tip || undefined}
		>
			{expando}
			{icon}
			<span className="label">{node.name}</span>
			<span className="counterNode marked">{node.markedcounter > 0 ? node.markedcounter : ""}</span>
			<span className="counterNode published">{node.publishedcounter > 0 ? node.publishedcounter : ""}</span>
			<span className="counterNode aux">{node.auxcounter > 0 ? node.auxcounter : ""}</span>
			<span className="counterNode unread">{node.unread > 0 ? node.unread : ""}</span>
		</div>
	);
}

interface MenuActions {
	catchup: (feed: number, is_cat: boolean) => void;
	postOpen: (method: string, feed: number) => void;
	collapse: () => void;
	close: () => void;
	edit: (feedId: number) => void;
}

/** _initContextMenus: regular feed / special feed / category / special cat. */
function menuItems(node: FeedNode, a: MenuActions): React.ReactNode[] {
	const items: React.ReactNode[] = [];
	const item = (label: string, fn: () => void, key: string) =>
		items.push(
			<div key={key} className="menuItem" onClick={fn}>
				{label}
			</div>,
		);

	if (node.type === "feed") {
		if (node.bare_id > 0) {
			item(__("Mark as read"), () => {a.catchup(node.bare_id, false); a.close();}, "mr");
			item(__("Edit feed"), () => {a.edit(node.bare_id); a.close();}, "ef");
			item(__("Open site"), () => {a.postOpen("opensite", node.bare_id); a.close();}, "os");
			items.push(<div key="sep" className="menuSep"></div>);
			item(__("Debug feed"), () => {a.postOpen("updatedebugger", node.bare_id); a.close();}, "df");
		} else {
			item(__("Mark as read"), () => {a.catchup(node.bare_id, false); a.close();}, "mr");
		}
	} else {
		if (node.bare_id === CATEGORY.SPECIAL) {
			item(__("Mark all feeds as read"), () => {a.catchup(node.bare_id, true); a.close();}, "ma");
		} else if (node.bare_id >= 0) {
			item(__("Mark as read"), () => {a.catchup(node.bare_id, true); a.close();}, "mr");
			item(__("(Un)collapse"), a.collapse, "cc");
		}
	}
	return items;
}
