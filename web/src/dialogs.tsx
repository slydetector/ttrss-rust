/**
 * The classic's CommonDialogs (tt-rss/js/CommonDialogs.js + js/Feeds.js
 * search/filter) as React modals: subscribe, edit feed, search, feed-tree
 * filter. Field names and RPCs mirror the reference dialogs; the server-
 * rendered `select` fragments (category lists) are embedded like the
 * classic's innerHTML.
 */
import {useCallback, useEffect, useState, type ReactNode} from "react";
import {rpc, csrfToken} from "./api";
import {notify, NOTIFY_ERROR, NOTIFY_INFO} from "./notify";
import {__} from "./i18n";

/* ------------------------------ the dialog ------------------------------ */

interface DialogProps {
	title: string;
	onClose: () => void;
	children: ReactNode;
}

/** A `fox.SingleUseDialog` lookalike: centered box, title bar, Esc/close. */
export function Dialog({title, onClose, children}: DialogProps) {
	useEffect(() => {
		const onKey = (e: KeyboardEvent) => {
			if (e.key === "Escape") onClose();
		};
		window.addEventListener("keydown", onKey);
		return () => window.removeEventListener("keydown", onKey);
	}, [onClose]);

	return (
		<>
			<div className="dialogBackdrop" onClick={onClose} onContextMenu={(e) => {e.preventDefault(); onClose();}} />
			<div className="dialog" role="dialog" aria-label={title}>
				<header className="dialogHeader">{title}</header>
				<div className="dialogBody">{children}</div>
			</div>
		</>
	);
}

function Btn({label, onClick, primary}: {label: string; onClick: () => void; primary?: boolean}) {
	return (
		<button className={`dialogBtn ${primary ? "primary" : ""}`} onClick={onClick}>
			{label}
		</button>
	);
}

/** The reference's `App.FormFields.select_hash` shape: {value: label}. */
type SelectHash = Record<string, string>;

function SelectHashSelect({
	name,
	value,
	options,
	onChange,
}: {
	name: string;
	value: string;
	options: SelectHash;
	onChange: (v: string) => void;
}) {
	return (
		<select name={name} value={value} onChange={(e) => onChange(e.target.value)}>
			{Object.entries(options).map(([v, label]) => (
				<option key={v} value={v}>
					{label}
				</option>
			))}
		</select>
	);
}

/* --------------------------- subscribe dialog --------------------------- */

/** `Feeds::subscribeToFeed` bootstrap (cat_select + update intervals). */
interface SubscribeBootstrap {
	cat_select: string;
	intervals: {update: SelectHash};
}

/** `Feeds::add` result codes (Feeds.php::_subscribe docs). */
const SUBSCRIBE_MSGS: Record<number, (rc: AddResult) => string> = {
	0: () => __("You are already subscribed to this feed."),
	2: () => __("Specified URL seems to be invalid."),
	3: () => __("Specified URL doesn't seem to contain any feeds."),
	5: (rc) => `${__("Couldn't download the specified URL.")}${rc.message ? " " + rc.message : ""}`,
	6: (rc) => `${__("Invalid content.")}${rc.message ? " " + rc.message : ""}`,
	7: () => __("Error while creating feed database entry."),
	8: () => __("You are not allowed to perform this operation."),
};

interface AddResult {
	code: number;
	message?: string;
	feeds?: Record<string, string>; // url -> title (code 4)
}

interface SubscribeProps {
	onClose: () => void;
	/** tree reload after a successful subscribe */
	onSubscribed: () => void;
}

export function SubscribeDialog({onClose, onSubscribed}: SubscribeProps) {
	const [boot, setBoot] = useState<SubscribeBootstrap | null>(null);
	const [feed, setFeed] = useState("");
	const [cat, setCat] = useState("0");
	const [interval, setInterval] = useState("0");
	const [needAuth, setNeedAuth] = useState(false);
	const [login, setLogin] = useState("");
	const [pass, setPass] = useState("");
	const [multiFeeds, setMultiFeeds] = useState<Record<string, string> | null>(null);
	const [error, setError] = useState<string | null>(null);
	const [busy, setBusy] = useState(false);

	useEffect(() => {
		rpc<SubscribeBootstrap>("Feeds", "subscribeToFeed")
			.then(setBoot)
			.catch((e) => notify(String(e), NOTIFY_ERROR));
	}, []);

	const submit = useCallback(async () => {
		setBusy(true);
		setError(null);
		try {
			const data = await rpc<{result: AddResult}>("Feeds", "add", {
				feed,
				cat,
				update_interval: interval,
				need_auth: needAuth || undefined,
				login,
				pass,
			});
			const rc = data.result;
			switch (rc.code) {
				case 1:
					notify(`${__("Subscribed to %s").replace("%s", feed)}`, NOTIFY_INFO);
					onSubscribed();
					onClose();
					break;
				case 4:
					setMultiFeeds(rc.feeds ?? {});
					break;
				default:
					setError(SUBSCRIBE_MSGS[rc.code]?.(rc) ?? JSON.stringify(rc));
			}
		} catch (e) {
			setError(String(e));
		} finally {
			setBusy(false);
		}
	}, [feed, cat, interval, needAuth, login, pass, onClose, onSubscribed]);

	if (!boot) return null;

	return (
		<Dialog title={__("Subscribe to feed")} onClose={onClose}>
			{error && <div className="dialogAlert alert-danger">{error}</div>}
			{multiFeeds && (
				<div className="dialogAlert alert-info">
					{__("Provided URL is a HTML page referencing multiple feeds, please select required feed from the dropdown menu below.")}
					<select
						className="multiFeedSelect"
						defaultValue=""
						onChange={(e) => {
							if (e.target.value) setFeed(e.target.value);
						}}
					>
						<option value="">{__("Expand to select feed")}</option>
						{Object.entries(multiFeeds).map(([url, title]) => (
							<option key={url} value={url}>
								{title}
							</option>
						))}
					</select>
				</div>
			)}
			<div className="dialogField">
				<input
					className="wide"
					placeholder={__("Feed or site URL")}
					value={feed}
					onChange={(e) => setFeed(e.target.value)}
					onKeyDown={(e) => e.key === "Enter" && !busy && submit()}
				/>
			</div>
			<div className="dialogField">
				<label>{__("Place in category:")}</label>
				<div
					className="serverSelect"
					dangerouslySetInnerHTML={{__html: boot.cat_select}}
					onChange={(e) => {
						const sel = (e.target as HTMLElement).closest(".dialogField")?.querySelector("select");
						if (sel) setCat(sel.value);
					}}
				/>
			</div>
			<div className="dialogField">
				<label>{__("Update interval:")}</label>
				<SelectHashSelect name="update_interval" value={interval} options={boot.intervals.update} onChange={setInterval} />
			</div>
			<div className="dialogField">
				<label className="checkbox">
					<input type="checkbox" checked={needAuth} onChange={(e) => setNeedAuth(e.target.checked)} />
					{__("This feed requires authentication.")}
				</label>
			</div>
			{needAuth && (
				<>
					<div className="dialogField">
						<input placeholder={__("Login")} value={login} onChange={(e) => setLogin(e.target.value)} />
					</div>
					<div className="dialogField">
						<input type="password" placeholder={__("Password")} value={pass} onChange={(e) => setPass(e.target.value)} />
					</div>
				</>
			)}
			<footer className="dialogFooter">
				<Btn label={__("Subscribe")} primary onClick={() => void submit()} />
				<Btn label={__("Cancel")} onClick={onClose} />
			</footer>
		</Dialog>
	);
}

/* ----------------------------- edit feed dialog ----------------------------- */

interface EditFeedBootstrap {
	feed: Record<string, unknown> & {
		id: number;
		title: string;
		feed_url: string;
		site_url: string;
		cat_id: number;
		feed_language: string;
		update_interval: number;
		purge_interval: number;
		auth_login: string;
		auth_pass: string;
		last_error: string;
		include_in_digest: boolean;
		always_display_enclosures: boolean;
		hide_images: boolean;
		cache_images: boolean;
		mark_unread_on_update: boolean;
	};
	cats: {enabled: boolean; select: string};
	lang: {enabled: boolean; default: string; all: string[]};
	intervals: {update: SelectHash; purge: SelectHash};
	force_purge: number;
	user: {access_level: number};
}

const ACCESS_LEVEL_READONLY = 4; // App.UserAccessLevels

const EDIT_OPTIONS: Array<[string, string, boolean]> = [
	["include_in_digest", __("Include in email digest"), false],
	["always_display_enclosures", __("Always display image attachments"), false],
	["hide_images", __("Do not embed media"), false],
	["cache_images", __("Cache media"), false],
	["mark_unread_on_update", __("Mark updated articles as unread"), false],
];

interface EditFeedProps {
	feedId: number;
	onClose: () => void;
	/** tree reload (after save / unsubscribe) */
	onSaved: () => void;
	/** the current view switched to the default feed (after unsubscribe) */
	onUnsubscribed: (feedId: number) => void;
}

export function EditFeedDialog({feedId, onClose, onSaved, onUnsubscribed}: EditFeedProps) {
	const [boot, setBoot] = useState<EditFeedBootstrap | null>(null);
	const [tab, setTab] = useState(0);
	const [title, setTitle] = useState("");
	const [feedUrl, setFeedUrl] = useState("");
	const [siteUrl, setSiteUrl] = useState("");
	const [cat, setCat] = useState("0");
	const [lang, setLang] = useState("");
	const [interval, setInterval] = useState("0");
	const [purge, setPurge] = useState("0");
	const [authLogin, setAuthLogin] = useState("");
	const [authPass, setAuthPass] = useState("");
	const [opts, setOpts] = useState<Record<string, boolean>>({});
	const [busy, setBusy] = useState(false);

	useEffect(() => {
		rpc<EditFeedBootstrap>("Pref_Feeds", "editfeed", {id: feedId})
			.then((b) => {
				setBoot(b);
				setTitle(b.feed.title);
				setFeedUrl(b.feed.feed_url);
				setSiteUrl(b.feed.site_url);
				setCat(String(b.feed.cat_id));
				setLang(b.feed.feed_language || b.lang.default);
				setInterval(String(b.feed.update_interval));
				setPurge(String(b.feed.purge_interval));
				setAuthLogin(b.feed.auth_login);
				setAuthPass(b.feed.auth_pass);
				setOpts({
					include_in_digest: b.feed.include_in_digest,
					always_display_enclosures: b.feed.always_display_enclosures,
					hide_images: b.feed.hide_images,
					cache_images: b.feed.cache_images,
					mark_unread_on_update: b.feed.mark_unread_on_update,
				});
			})
			.catch((e) => notify(String(e), NOTIFY_ERROR));
	}, [feedId]);

	const save = useCallback(async () => {
		setBusy(true);
		try {
			await rpc("Pref_Feeds", "editSave", {
				id: feedId,
				title,
				feed_url: feedUrl,
				site_url: siteUrl,
				cat_id: cat,
				feed_language: lang,
				update_interval: interval,
				purge_interval: purge,
				auth_login: authLogin,
				auth_pass: authPass,
				include_in_digest: opts.include_in_digest || undefined,
				always_display_enclosures: opts.always_display_enclosures || undefined,
				hide_images: opts.hide_images || undefined,
				cache_images: opts.cache_images || undefined,
				mark_unread_on_update: opts.mark_unread_on_update || undefined,
			});
			onSaved();
			onClose();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	}, [feedId, title, feedUrl, siteUrl, cat, lang, interval, purge, authLogin, authPass, opts, onClose, onSaved]);

	const unsubscribe = useCallback(() => {
		const b = boot!;
		if (!window.confirm(`${__("Unsubscribe from %s?").replace("%s", b.feed.title)}`)) return;
		void rpc("Pref_Feeds", "remove", {ids: feedId})
			.then(() => {
				onUnsubscribed(feedId);
				onClose();
			})
			.catch((e) => notify(String(e), NOTIFY_ERROR));
	}, [boot, feedId, onClose, onUnsubscribed]);

	if (!boot) return null;
	const isReadonly = boot.user.access_level === ACCESS_LEVEL_READONLY;

	return (
		<Dialog title={__("Edit feed")} onClose={onClose}>
			<div className="dialogTabs">
				{[__("General"), __("Authentication"), __("Options")].map((t, i) => (
					<div key={t} className={`dialogTab ${i === tab ? "active" : ""}`} onClick={() => setTab(i)}>
						{t}
					</div>
				))}
			</div>
			{tab === 0 && (
				<>
					<div className="dialogField">
						<input
							className="wide"
							placeholder={__("Feed title")}
							value={title}
							onChange={(e) => setTitle(e.target.value)}
						/>
					</div>
					<div className="dialogField">
						<label>{__("URL:")}</label>
						<input
							placeholder={__("Feed URL")}
							value={feedUrl}
							onChange={(e) => setFeedUrl(e.target.value)}
						/>
						{boot.feed.last_error && (
							<i className="material-icons dialogError" title={boot.feed.last_error}>
								error
							</i>
						)}
					</div>
					{boot.cats.enabled && (
						<div className="dialogField">
							<label>{__("Place in category:")}</label>
							<div
								className="serverSelect"
								dangerouslySetInnerHTML={{__html: boot.cats.select}}
								onChange={(e) => {
									const sel = (e.target as HTMLElement).closest(".dialogField")?.querySelector("select");
									if (sel) setCat(sel.value);
								}}
							/>
						</div>
					)}
					<div className="dialogField">
						<label>{__("Site URL:")}</label>
						<input
							placeholder={__("Site URL")}
							value={siteUrl}
							onChange={(e) => setSiteUrl(e.target.value)}
						/>
					</div>
					{boot.lang.enabled && (
						<div className="dialogField">
							<label>{__("Language:")}</label>
							<select value={lang} onChange={(e) => setLang(e.target.value)}>
								{boot.lang.all.map((l) => (
									<option key={l} value={l}>
										{l}
									</option>
								))}
							</select>
						</div>
					)}
					<hr className="dialogHr" />
					<div className="dialogField">
						<label>{__("Update interval:")}</label>
						<SelectHashSelect
							name="update_interval"
							value={interval}
							options={boot.intervals.update}
							onChange={setInterval}
						/>
						{isReadonly && <span className="muted">({__("read-only")})</span>}
					</div>
					<div className="dialogField">
						<label>{__("Article purging:")}</label>
						<SelectHashSelect
							name="purge_interval"
							value={purge}
							options={boot.intervals.purge}
							onChange={setPurge}
						/>
					</div>
				</>
			)}
			{tab === 1 && (
				<>
					<div className="dialogField">
						<label>{__("Login:")}</label>
						<input value={authLogin} onChange={(e) => setAuthLogin(e.target.value)} />
					</div>
					<div className="dialogField">
						<label>{__("Password:")}</label>
						<input type="password" value={authPass} onChange={(e) => setAuthPass(e.target.value)} />
					</div>
				</>
			)}
			{tab === 2 && (
				<div className="dialogNarrow">
					{EDIT_OPTIONS.map(([name, label]) => (
						<div className="dialogField" key={name}>
							<label className="checkbox">
								<input
									type="checkbox"
									checked={!!opts[name]}
									onChange={(e) => setOpts((p) => ({...p, [name]: e.target.checked}))}
								/>
								{label}
							</label>
						</div>
					))}
				</div>
			)}
			<footer className="dialogFooter">
				<Btn
					label={busy ? __("Saving...") : __("Save")}
					primary
					onClick={() => !busy && void save()}
				/>
				<Btn label={__("Cancel")} onClick={onClose} />
				<div className="spacer" />
				<Btn label={__("Unsubscribe")} onClick={unsubscribe} />
			</footer>
		</Dialog>
	);
}

/* ------------------------------ search dialog ------------------------------ */

interface SearchBootstrap {
	show_language: boolean;
	show_syntax_help: boolean;
	all_languages: string[];
	default_language: string;
}

interface SearchProps {
	onClose: () => void;
	placeholder: string;
	/** the current query (pre-filled) */
	current: {query: string; search_language: string} | null;
	/** apply the search — the headlines view re-runs with the query */
	onSearch: (q: {query: string; search_language: string} | null) => void;
}

export function SearchDialog({onClose, placeholder, current, onSearch}: SearchProps) {
	const [boot, setBoot] = useState<SearchBootstrap | null>(null);
	const [query, setQuery] = useState(current?.query ?? "");
	const [language, setLanguage] = useState(current?.search_language ?? "");

	useEffect(() => {
		rpc<SearchBootstrap>("Feeds", "search").then(setBoot).catch((e) => notify(String(e), NOTIFY_ERROR));
	}, []);

	const submit = useCallback(() => {
		onSearch(query.trim() ? {query: query.trim(), search_language: language} : null);
		onClose();
	}, [query, language, onSearch, onClose]);

	if (!boot) return null;

	return (
		<Dialog title={__("Search")} onClose={onClose}>
			<div className="dialogField">
				<input
					className="wide"
					type="search"
					placeholder={placeholder}
					value={query}
					onChange={(e) => setQuery(e.target.value)}
					onKeyDown={(e) => e.key === "Enter" && submit()}
					autoFocus
				/>
			</div>
			{boot.show_language && (
				<div className="dialogField">
					<label className="inline">{__("Language:")}</label>
					<select
						title={__("Used for word stemming")}
						value={language}
						onChange={(e) => setLanguage(e.target.value)}
					>
						<option value="" />
						{boot.all_languages.map((l) => (
							<option key={l} value={l}>
								{l}
							</option>
						))}
					</select>
				</div>
			)}
			{current && (
				<div className="dialogField">
					<label className="checkbox">
						<input
							type="checkbox"
							checked
							onChange={(e) => {
								if (!e.target.checked) {
									onSearch(null);
									onClose();
								}
							}}
						/>
						{__("Search in progress — untick to cancel")}
					</label>
				</div>
			)}
			<footer className="dialogFooter">
				{boot.show_syntax_help && (
					<a
						className="dialogHelp"
						target="_blank"
						rel="noreferrer"
						href="https://tt-rss.org/docs/Search.html"
					>
						{__("Search syntax")}
					</a>
				)}
				<Btn label={__("Search")} primary onClick={submit} />
				<Btn label={__("Cancel")} onClick={onClose} />
			</footer>
		</Dialog>
	);
}

/* --------------------------- filter feeds dialog --------------------------- */

interface FilterFeedsProps {
	onClose: () => void;
	current: string;
	onFilter: (q: string) => void;
}

/** `Feeds.filter` — filters the feed tree (the getfeedtree `search` param). */
export function FilterFeedsDialog({onClose, current, onFilter}: FilterFeedsProps) {
	const [q, setQ] = useState(current);
	return (
		<Dialog title={__("Search feeds")} onClose={onClose}>
			<div className="dialogField">
				<input
					className="wide"
					type="search"
					placeholder={__("Show feeds matching...")}
					value={q}
					onChange={(e) => setQ(e.target.value)}
					onKeyDown={(e) => {
						if (e.key === "Enter") {
							onFilter(q.trim());
							onClose();
						}
					}}
					autoFocus
				/>
			</div>
			{current && (
				<div className="dialogField">
					<button
						className="linkBtn"
						onClick={() => {
							onFilter("");
							onClose();
						}}
					>
						{__("Clear filter")}
					</button>
				</div>
			)}
			<footer className="dialogFooter">
				<Btn
					label={__("Search")}
					primary
					onClick={() => {
						onFilter(q.trim());
						onClose();
					}}
				/>
				<Btn label={__("Cancel")} onClick={onClose} />
			</footer>
		</Dialog>
	);
}

/* ---------------------------- hotkey help dialog ---------------------------- */

/** `App.hotkeyHelp` — the RPC/hotkeyhelp HTML in a dialog. */
export function HotkeyHelpDialog({onClose}: {onClose: () => void}) {
	const [html, setHtml] = useState<string | null>(null);

	useEffect(() => {
		// the classic's xhr.post auto-injects the csrf token (App.init's
		// aspect.before on dojo.xhrPost) — a bare GET would trip the CSRF gate
		fetch("../backend.php?op=RPC&method=hotkeyhelp&csrf_token=" + encodeURIComponent(csrfToken()), {credentials: "same-origin"})
			.then((r) => r.text())
			.then(setHtml)
			.catch(() => setHtml("<p>failed to load</p>"));
	}, []);

	return (
		<Dialog title={__("Keyboard shortcuts")} onClose={onClose}>
			{html === null ? (
				<div className="dialogLoading">{__("Loading, please wait...")}</div>
			) : (
				<div className="hotkeyHelp" dangerouslySetInnerHTML={{__html: html}} />
			)}
			<footer className="dialogFooter">
				<Btn label={__("Close")} primary onClick={onClose} />
			</footer>
		</Dialog>
	);
}
