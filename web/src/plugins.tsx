/**
 * Phase 5 — the shipped plugins' JS behaviors, ported to the React shell.
 *
 * The classic loads each active plugin's JS (server-rendered <script>s);
 * the server-rendered HTML they inject (row buttons, the toolbar button,
 * dialog bodies) references the classic globals — `Plugins.Note.edit(id)`,
 * `Plugins.Share.shareArticle(id)`, `Plugins.Psql_Trgm.showRelated(id)`,
 * `Plugins.Toggle_Sidebar.toggle(el)`, `Feeds.open({feed: …})`.
 * `installPluginGlobals` defines those globals (gated on the bootstrap's
 * enabled-plugin list, like the classic's per-plugin <script> loading),
 * routed into React dialog/selection state.
 *
 * TODO(port): hotkeys_force_top / hotkeys_noscroll / hotkeys_swap_jk —
 * these tweak the article-cursor navigation (Headlines.move), which the
 * v1 shell tracks by click only; no-op here, active once the cursor keys
 * exist. The three plugin prefs surfaces (af_psql_trgm's prefs tab,
 * share's "Unshare all articles" prefs section) render on the classic's
 * prefs tabs, which the React prefs view does not (later phase).
 */
import {useEffect, useState} from "react";
import {enabledPlugins, rpc, rpcText} from "./api";
import {Dialog} from "./dialogs";
import {__} from "./i18n";
import {NOTIFY_ERROR, NOTIFY_INFO, notify} from "./notify";

export type PluginDialog =
	| {kind: "note"; id: number}
	| {kind: "share"; id: number}
	| {kind: "related"; id: number};

/** The React dialog opener the globals route into (set by App). */
let openPluginDialog: (d: PluginDialog) => void = () => {};
export function setPluginDialogOpener(fn: (d: PluginDialog) => void): void {
	openPluginDialog = fn;
}

/** The React feed-selection opener the `Feeds.open` shim routes into. */
let openFeed: (feed: number | string) => void = () => {};
export function setPluginFeedOpener(fn: (feed: number | string) => void): void {
	openFeed = fn;
}

/** The `window.Plugins` / `window.Feeds` globals the server-rendered
    onclick handlers call. Call once after initCsrf (the enabled list is
    known). */
export function installPluginGlobals(): void {
	const enabled = enabledPlugins();
	const w = window as unknown as Record<string, unknown>;
	const P = (w.Plugins as Record<string, unknown>) ?? {};
	if (enabled.includes("note")) {
		P.Note = {edit: (id: number) => openPluginDialog({kind: "note", id})};
	}
	if (enabled.includes("share")) {
		P.Share = {shareArticle: (id: number) => openPluginDialog({kind: "share", id})};
	}
	if (enabled.includes("af_psql_trgm")) {
		P.Psql_Trgm = {showRelated: (id: number) => openPluginDialog({kind: "related", id})};
	}
	if (enabled.includes("toggle_sidebar")) {
		P.Toggle_Sidebar = {
			/** `Plugins.Toggle_Sidebar.toggle` (toggle_sidebar/init.js):
			    flip the feed pane + swap the chevron. */
			toggle: (el?: Element) => {
				const pane = document.querySelector(".feedsHolder");
				const hidden = pane?.classList.toggle("paneHidden") ?? false;
				const label = el
					? el.querySelector("i.toggle-sidebar-label")
					: document.querySelector("i.toggle-sidebar-label");
				if (label) label.textContent = hidden ? "chevron_right" : "chevron_left";
			},
		};
	}
	w.Plugins = P;
	const F = (w.Feeds as Record<string, unknown>) ?? {};
	F.open = (sel: {feed: number | string; is_cat?: boolean}) => openFeed(sel.feed);
	w.Feeds = F;
}

/** af_zz_vidmute — mute every <video> in the rendered article rows
    (the classic's HOOK_ARTICLE_RENDERED(_CDM) mute). */
export function muteArticleVideos(container: HTMLElement | null): void {
	if (!container) return;
	if (!enabledPlugins().includes("af_zz_vidmute")) return;
	container.querySelectorAll("video").forEach((v) => (v.muted = true));
}

/** shorten_expanded — collapse a rendered row whose content exceeds 1.5×
    the viewport (the classic's ResizeObserver pass) + the "Expand
    article" button. The row's content DOM is untouched except the
    server-sanitized innerHTML, so a post-render pass is the port. */
export function shortenExpandedRow(row: HTMLElement): void {
	if (!enabledPlugins().includes("shorten_expanded")) return;
	if (row.hasAttribute("data-already-shortened")) return;
	const content = row.querySelector<HTMLElement>(".content");
	const inner = row.querySelector<HTMLElement>(".content-inner");
	if (!content || !inner) return;
	if (content.offsetHeight < 1.5 * window.innerHeight) return;
	row.setAttribute("data-already-shortened", "");
	const btn = document.createElement("button");
	btn.type = "button";
	btn.className = "alt-info expand-prompt";
	btn.textContent = `+ ${__("Expand article")}`;
	btn.addEventListener("click", (e) => {
		e.stopPropagation();
		row.removeAttribute("data-already-shortened");
		inner.style.maxHeight = "";
		btn.remove();
	});
	inner.style.maxHeight = "80vh";
	inner.style.overflow = "hidden";
	inner.style.textOverflow = "ellipsis";
	const host = (inner.parentElement as HTMLElement) ?? content;
	host.insertBefore(btn, inner.nextSibling);
}

/* --------------------------- the dialogs ---------------------------- */

/** Strip the classic `<footer>` from a server-rendered dialog body — the
    React footer below replaces it (same labels; the server buttons target
    the Dojo dialog framework). */
function stripFooter(html: string): string {
	const m = html.match(/<footer[\s\S]*?<\/footer>/);
	return m ? html.replace(m[0], "") : html;
}

/** The note plugin's `edit` dialog: the server-rendered form (a textarea)
    + Save (`note/setNote` → {id, note}) / Cancel. */
function NoteDialog({id, onClose, onSaved}: {
	id: number;
	onClose: () => void;
	onSaved: (id: number, note: string) => void;
}) {
	const [body, setBody] = useState("");
	const [busy, setBusy] = useState(false);

	useEffect(() => {
		void (async () => {
			try {
				setBody(stripFooter(await rpcText("PluginHandler", "edit", {plugin: "note", id})));
			} catch (e) {
				notify(String(e), NOTIFY_ERROR);
			}
		})();
	}, [id]);

	const save = async () => {
		const ta = document.querySelector<HTMLTextAreaElement>(".dialogBody textarea");
		if (!ta) return;
		setBusy(true);
		try {
			const reply = (await rpc("PluginHandler", "setNote", {
				plugin: "note",
				id,
				note: ta.value,
			})) as {id: number; note: string};
			onSaved(reply.id, reply.note);
			onClose();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	return (
		<Dialog title={__("Edit article note")} onClose={onClose}>
			{body ? (
				<div dangerouslySetInnerHTML={{__html: body}} />
			) : (
				<div className="dialogLoading">{__("Loading, please wait...")}</div>
			)}
			<div className="dialogFooter">
				<button className="alt-primary" disabled={busy || !body} onClick={() => void save()}>
					{__("Save")}
				</button>
				<button onClick={onClose}>{__("Cancel")}</button>
			</div>
		</Dialog>
	);
}

/** The share plugin's `shareDialog`: the server-rendered panel (the
    unique-URL link) + the classic footer (Unshare article / Generate new
    URL / Close this window). */
function ShareDialog({id, onClose, onChanged}: {
	id: number;
	onClose: () => void;
	/** (shared: boolean) — App re-renders the row's icon state. */
	onChanged: (shared: boolean) => void;
}) {
	const [body, setBody] = useState("");
	const [busy, setBusy] = useState(false);

	useEffect(() => {
		void (async () => {
			try {
				setBody(stripFooter(await rpcText("PluginHandler", "shareDialog", {plugin: "share", id})));
				onChanged(true);
			} catch (e) {
				notify(String(e), NOTIFY_ERROR);
			}
		})();
	}, [id, onChanged]);

	const newurl = async () => {
		if (!window.confirm(__("Generate new share URL for this article?"))) return;
		setBusy(true);
		try {
			const reply = (await rpc("PluginHandler", "newkey", {plugin: "share", id})) as {
				link: string;
			};
			const target = document.querySelector<HTMLAnchorElement>(".dialogBody a.target-url");
			if (reply.link && target) {
				target.innerHTML = target.innerHTML.replace(/&amp;key=.*$/, "&amp;key=" + reply.link);
				target.href = target.href.replace(/&key=.*$/, "&key=" + reply.link);
			}
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	const unshare = async () => {
		if (!window.confirm(__("Remove sharing for this article?"))) return;
		setBusy(true);
		try {
			const reply = await rpcText("PluginHandler", "unshare", {plugin: "share", id});
			notify(reply, NOTIFY_INFO);
			onChanged(false);
			onClose();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	return (
		<Dialog title={__("Share article by URL")} onClose={onClose}>
			{body ? (
				<div dangerouslySetInnerHTML={{__html: body}} />
			) : (
				<div className="dialogLoading">{__("Loading, please wait...")}</div>
			)}
			<div className="dialogFooter">
				<button className="alt-danger" disabled={busy} onClick={() => void unshare()}>
					{__("Unshare article")}
				</button>
				<button disabled={busy} onClick={() => void newurl()}>
					{__("Generate new URL")}
				</button>
				<button className="alt-primary" onClick={onClose}>
					{__("Close this window")}
				</button>
			</div>
		</Dialog>
	);
}

/** af_psql_trgm's `showRelated` dialog (the "Related articles" list). */
function RelatedDialog({id, onClose}: {id: number; onClose: () => void}) {
	// `null` = still loading — an EMPTY reply is valid (the plugin returns
	// "" when no related articles exist, and the classic shows an empty body).
	const [body, setBody] = useState<string | null>(null);

	useEffect(() => {
		void (async () => {
			try {
				setBody(stripFooter(await rpcText("PluginHandler", "showrelated", {plugin: "af_psql_trgm", id})));
			} catch (e) {
				notify(String(e), NOTIFY_ERROR);
				setBody("");
			}
		})();
	}, [id]);

	return (
		<Dialog title={__("Related articles")} onClose={onClose}>
			{body === null ? (
				<div className="dialogLoading">{__("Loading, please wait...")}</div>
			) : (
				<div dangerouslySetInnerHTML={{__html: body}} />
			)}
			<div className="dialogFooter">
				<button className="alt-primary" onClick={onClose}>
					{__("Close this window")}
				</button>
			</div>
		</Dialog>
	);
}

export function PluginDialogs({
	dialog,
	onClose,
	onNoteSaved,
	onShareChanged,
}: {
	dialog: PluginDialog | null;
	onClose: () => void;
	onNoteSaved: (id: number, note: string) => void;
	onShareChanged: (shared: boolean) => void;
}) {
	if (!dialog) return null;
	if (dialog.kind === "note")
		return <NoteDialog id={dialog.id} onClose={onClose} onSaved={onNoteSaved} />;
	if (dialog.kind === "share")
		return (
			<ShareDialog id={dialog.id} onClose={onClose} onChanged={onShareChanged} />
		);
	return <RelatedDialog id={dialog.id} onClose={onClose} />;
}

/** `Article.renderNote` (the classic's core JS): the note block at the top
    of the row's content (hidden when empty; clickable when the note
    plugin is active). */
export function NoteBlock({id, note, onEdit}: {
	id: number;
	note: string;
	onEdit: ((id: number) => void) | null;
}) {
	return (
		<div className="article-note" data-note-for={id} style={note ? undefined : {display: "none"}}
			onClick={onEdit ? (e) => {
				e.stopPropagation();
				onEdit(id);
			} : undefined}
		>
			<i className="material-icons">note</i>
			<div className="body">{note}</div>
		</div>
	);
}
