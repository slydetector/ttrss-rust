/**
 * Phase 4: the Preferences view (docs/22) — the React port of the classic
 * prefs.php page (`backend.php?op=Pref_Prefs`: the AccordionContainer with
 * the "Personal data / Authentication", "Preferences" and "Plugins" panes).
 *
 * The classic shell gets this data server-rendered into the Dojo panes; the
 * static React app fetches the same data from the port's bootstrap
 * `GET <base>/web/prefs.json` (see `pref_ui::prefs_boot`) and saves through
 * the same RPCs (`Pref_Prefs::saveconfig` and friends).
 */
import {useCallback, useEffect, useState} from "react";
import {rpc, rpcText} from "./api";
import {notify, NOTIFY_INFO, NOTIFY_ERROR} from "./notify";
import {__} from "./i18n";

interface PrefField {
	kind: "field";
	name: string;
	type: "bool" | "int" | "str";
	value: string;
	short_desc: string;
	help_text: string | null;
}
interface PrefSection {
	title: string;
	items: (PrefField | {kind: "sep"})[];
}
interface AppPassword {
	id: number;
	title: string;
	created: string;
	last_used: string;
}
interface PluginRow {
	name: string;
	is_local: boolean;
	system_enabled: boolean;
	user_enabled: boolean;
	/** `is_system` in the PHP (system plugins: checkbox disabled). */
	is_system: boolean;
	version: string;
	author: string;
	description: string;
	more_info: string;
}
interface PrefsBoot {
	sections: PrefSection[];
	boolean_prefs: string[];
	options: {
		languages: [string, string][];
		timezones: string[];
		themes: [string, string][];
		intervals: [string, string][];
		ts_languages: string[];
	};
	server_time: string;
	force_purge: number;
	profile: number | null;
	is_admin: boolean;
	auth: {
		module: string;
		internal: boolean;
		full_name: string;
		email: string;
		otp: {enabled: boolean; secret: string | null; qrcode: string | null};
		app_passwords: AppPassword[];
	};
}

/** value -> form-encoded field, per the classic's `saveconfig` contract:
    checkboxes post "true"/"false" (the `boolean_prefs` list covers the
    unchecked ones), everything else posts the raw string. */
function saveParams(values: Record<string, string>, boot: PrefsBoot): Record<string, string> {
	const p: Record<string, string> = {...values};
	p.boolean_prefs = boot.boolean_prefs.join(",");
	return p;
}

export function PrefsView({onExit, onTheme}: {onExit: () => void; onTheme: (t: string) => void}) {
	const [boot, setBoot] = useState<PrefsBoot | null>(null);
	const [error, setError] = useState("");
	const [busy, setBusy] = useState(false);

	const load = useCallback(async () => {
		try {
			const res = await fetch("prefs.json", {credentials: "same-origin"});
			if (!res.ok) throw new Error(`prefs bootstrap failed: HTTP ${res.status}`);
			const b = (await res.json()) as PrefsBoot;
			setBoot(b);
			// A saved theme change (PREFS_NEED_RELOAD) re-applies the
			// `<link id="theme_css">` in the shell (the classic reloads the
			// page; the React app swaps the stylesheet).
			const theme =
				b.sections
					.flatMap((sec) => sec.items)
					.find((i): i is PrefField => i.kind === "field" && i.name === "USER_CSS_THEME")
					?.value ?? "";
			onTheme(theme);
			setError("");
		} catch (e) {
			setError(String(e));
		}
	}, [onTheme]);

	useEffect(() => {
		void load();
	}, [load]);

	if (error) return <div className="prefsPage prefsError">{__("Error")}: {error}</div>;
	if (!boot) return <div className="prefsPage">{__("Loading, please wait...")}</div>;

	return (
		<div className="prefsPage">
			<div className="prefsHeader">
				<a href="#" onClick={(e) => {e.preventDefault(); onExit();}}>
					{__("Exit preferences")}
				</a>
			</div>
			<Accordion
				panes={[
					{
						icon: "person",
						title: __("Personal data / Authentication"),
						body: <AuthPane boot={boot} onChanged={load} busy={busy} setBusy={setBusy} />,
					},
					{
						icon: "settings",
						title: __("Preferences"),
						selected: true,
						body: (
							<PrefsPane
								boot={boot}
								onExit={onExit}
								onBoot={setBoot}
								busy={busy}
								setBusy={setBusy}
							/>
						),
					},
					{
						icon: "extension",
						title: __("Plugins"),
						body: <PluginsPane busy={busy} setBusy={setBusy} />,
					},
				]}
			/>
		</div>
	);
}

/** The classic's `dijit.layout.AccordionContainer` — one pane open at a
    time, the "Preferences" pane selected by default. Closed panes stay
    mounted (the dojo accordion hides them via CSS) so form state survives
    pane switches. */
function Accordion({panes}: {
	panes: {icon: string; title: string; body: React.ReactNode; selected?: boolean}[];
}) {
	const [open, setOpen] = useState(panes.findIndex((p) => p.selected));
	return (
		<div className="prefsAccordion">
			{panes.map((p, i) => (
				<div key={p.title} className={"accordionPane" + (i === open ? " open" : "")}>
					<div className="accordionTitle" onClick={() => setOpen(i)}>
						<i className="material-icons">{p.icon}</i> {p.title}
					</div>
					<div className="accordionBody">{p.body}</div>
				</div>
			))}
		</div>
	);
}

// ---------------------------------------------------------------------------
// The "Preferences" pane — the pref list (sections from the bootstrap) + the
// save bar. Mirrors `Pref_Prefs::index_prefs_list` control-for-control.
// ---------------------------------------------------------------------------

function PrefsPane({boot, onExit, onBoot, busy, setBusy}: {
	boot: PrefsBoot;
	onExit: () => void;
	onBoot: (b: PrefsBoot) => void;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	// The form state: raw string values (the classic's input values).
	const [values, setValues] = useState<Record<string, string>>(() => initValues(boot));

	// A refetch (PREFS_NEED_RELOAD) re-seeds the form from the new values.
	useEffect(() => {
		setValues(initValues(boot));
	}, [boot]);

	const set = (name: string, v: string) => setValues((old) => ({...old, [name]: v}));

	// `index_prefs`: saveconfig (quit=1 posts nothing extra — the classic
	// posts the same form; "Save and exit" just navigates on success).
	const save = async (andExit: boolean) => {
		setBusy(true);
		try {
			const reply = await rpcText("Pref_Prefs", "saveconfig", saveParams(values, boot));
			if (reply === "PREFS_NEED_RELOAD") {
				// theme/language change: the classic does window.location.reload();
				// the React app refetches the bootstrap (the form re-seeds).
				const res = await fetch("prefs.json", {credentials: "same-origin"});
				if (res.ok) onBoot((await res.json()) as PrefsBoot);
				notify(__("The configuration was saved."), NOTIFY_INFO);
			} else {
				notify(reply, NOTIFY_INFO);
			}
			if (andExit) onExit();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	const reset = async () => {
		if (!window.confirm(__("Reset to defaults?"))) return;
		setBusy(true);
		try {
			// `Helpers.Prefs.confirmReset`: resetconfig, then a page refresh —
			// the classic toasts the raw "PREFS_NEED_RELOAD" reply (kept).
			const reply = await rpcText("Pref_Prefs", "resetconfig");
			const res = await fetch("prefs.json", {credentials: "same-origin"});
			if (res.ok) onBoot((await res.json()) as PrefsBoot);
			notify(reply, NOTIFY_INFO);
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	// `Manage profiles` + the theme `Customize` CSS editor + the digest
	// `Preview` dialog: later-phase (the classic's Helpers.Prefs dialogs).
	// TODO(port): prefs profile management (Helpers.Profiles), CSS customize
	// (Helpers.Prefs.customizeCSS), digest preview (Helpers.Digest.preview).
	const laterPhase = (what: string) =>
		notify(`${what}: ${__("implemented in a later phase")}`, NOTIFY_INFO);

	const force = boot.force_purge !== 0;

	return (
		<div className="prefsForm">
			{boot.profile !== null && (
				<div className="alert alert-info">
					{__("Some preferences are only available in default profile.")}
				</div>
			)}
			{boot.sections.map((section) => (
				<div key={section.title}>
					<h2>{section.title}</h2>
					{section.items.map((item, i) =>
						item.kind === "sep" ? (
							<hr key={i} />
						) : (
							<fieldset key={item.name} className="prefs">
								<label>
									{item.short_desc}:
								</label>
								<PrefControl item={item} boot={boot} force={force} value={values[item.name] ?? ""} onChange={(v) => set(item.name, v)} laterPhase={laterPhase} />
								{item.help_text && (
									<div className="help-text text-muted">{item.help_text}</div>
								)}
							</fieldset>
						),
					)}
				</div>
			))}
			<div className="prefsSaveBar">
				<button className="alt-primary" disabled={busy} onClick={() => void save(false)}>
					{__("Save configuration")}
				</button>
				<button disabled={busy} onClick={() => void save(true)}>
					{__("Save and exit")}
				</button>
				<button onClick={() => laterPhase(__("Manage profiles"))}>
					<i className="material-icons">settings</i> {__("Manage profiles")}
				</button>
				<button className="alt-danger" onClick={() => void reset()}>
					<i className="material-icons">clear</i> {__("Reset to defaults")}
				</button>
			</div>
		</div>
	);
}

function initValues(boot: PrefsBoot): Record<string, string> {
	const v: Record<string, string> = {};
	for (const section of boot.sections)
		for (const item of section.items)
			if (item.kind === "field") v[item.name] = item.value;
	return v;
}

/** The per-pref control — the PHP's `index_prefs_list` if/else chain. */
function PrefControl({item, boot, force, value, onChange, laterPhase}: {
	item: PrefField;
	boot: PrefsBoot;
	force: boolean;
	value: string;
	onChange: (v: string) => void;
	laterPhase: (what: string) => void;
}) {
	const o = boot.options;
	switch (item.name) {
		case "USER_LANGUAGE":
			return (
				<select value={value} onChange={(e) => onChange(e.target.value)} className="prefsSelect">
					{o.languages.map(([v, label]) => (
						<option key={v} value={v}>{label}</option>
					))}
				</select>
			);
		case "USER_TIMEZONE":
			return (
				<select value={value} onChange={(e) => onChange(e.target.value)} className="prefsSelect">
					{o.timezones.map((tz) => (
						<option key={tz} value={tz}>{tz}</option>
					))}
				</select>
			);
		case "USER_CSS_THEME":
			return (
				<span>
					<select value={value} onChange={(e) => onChange(e.target.value)} className="prefsSelect">
						{o.themes.map(([v, label]) => (
							<option key={v} value={v}>{label}</option>
						))}
					</select>
					{" "}
					<button type="button" onClick={() => laterPhase(__("Customize"))}>
						{__("Customize")}
					</button>{" "}
					<a
						className="alt-info"
						href="https://tt-rss.org/docs/Themes.html"
						target="_blank"
						rel="noreferrer"
					>
						<i className="material-icons">open_in_new</i> {__("More themes...")}
					</a>
				</span>
			);
		case "DEFAULT_UPDATE_INTERVAL":
			return (
				<select value={value} onChange={(e) => onChange(e.target.value)} className="prefsSelect">
					{o.intervals.map(([v, label]) => (
						<option key={v} value={v}>{label}</option>
					))}
				</select>
			);
		case "DEFAULT_SEARCH_LANGUAGE":
			return (
				<select value={value} onChange={(e) => onChange(e.target.value)} className="prefsSelect">
					{o.ts_languages.map((lang) => (
						<option key={lang} value={lang}>{lang}</option>
					))}
				</select>
			);
		case "BLACKLISTED_TAGS":
			return (
				<textarea
					rows={4}
					className="prefsTextarea"
					value={value}
					onChange={(e) => onChange(e.target.value)}
				/>
			);
		case "SSL_CERT_SERIAL":
			// The Register/Clear buttons fill the input from the server's
			// certificate serial — later-phase (the port has no equivalent
			// `SSL_certificate_id()` bootstrap field yet).
			return (
				<span>
					<input readOnly value={value} />{" "}
					<a
						className="alt-info"
						href="https://tt-rss.org/docs/SSL-Certificate-Authentication.html"
						target="_blank"
						rel="noreferrer"
					>
						<i className="material-icons">help</i> {__("More info...")}
					</a>
				</span>
			);
		case "DIGEST_PREFERRED_TIME":
			return (
				<input
					value={value}
					placeholder="12:00"
					onChange={(e) => onChange(e.target.value)}
				/>
			);
		default: {
			if (item.type === "bool") {
				const checked = force && item.name === "PURGE_UNREAD_ARTICLES" ? true : value === "true";
				const disabled = force && (item.name === "PURGE_UNREAD_ARTICLES" || item.name === "PURGE_OLD_DAYS");
				return (
					<label className="checkbox">
						<input
							type="checkbox"
							checked={checked}
							disabled={disabled}
							onChange={(e) => onChange(e.target.checked ? "true" : "false")}
						/>
					</label>
				);
			}
			const numeric =
				item.name === "FRESH_ARTICLE_MAX_AGE" ||
				item.name === "RECENTLY_READ_MAX_AGE" ||
				item.name === "PURGE_OLD_DAYS" ||
				item.name === "DIGEST_MIN_SCORE";
			return (
				<input
					type={numeric ? "number" : "text"}
					value={force && item.name === "PURGE_OLD_DAYS" ? String(boot.force_purge) : value}
					onChange={(e) => onChange(e.target.value)}
				/>
			);
		}
	}
}

// ---------------------------------------------------------------------------
// The "Personal data / Authentication" pane — the classic's `index_auth`
// TabContainer (Personal data / Password / App passwords / Authenticator).
// ---------------------------------------------------------------------------

function AuthPane({boot, onChanged, busy, setBusy}: {
	boot: PrefsBoot;
	onChanged: () => Promise<void>;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	const [tab, setTab] = useState(0);
	return (
		<div>
			<div className="prefsSubTabs">
				{[__("Personal data"), __("Password"), __("App passwords"), __("Authenticator (OTP)")].map(
					(t, i) => (
						<button
							key={t}
							className={"subTab" + (i === tab ? " active" : "")}
							onClick={() => setTab(i)}
						>
							{t}
						</button>
					),
				)}
			</div>
			{tab === 0 && <PersonalDataForm boot={boot} onChanged={onChanged} busy={busy} setBusy={setBusy} />}
			{tab === 1 && <PasswordForm boot={boot} busy={busy} setBusy={setBusy} />}
			{tab === 2 && <AppPasswordsPane boot={boot} onChanged={onChanged} busy={busy} setBusy={setBusy} />}
			{tab === 3 && <OtpPane boot={boot} onChanged={onChanged} busy={busy} setBusy={setBusy} />}
		</div>
	);
}

function PersonalDataForm({boot, onChanged, busy, setBusy}: {
	boot: PrefsBoot;
	onChanged: () => Promise<void>;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	const [fullName, setFullName] = useState(boot.auth.full_name);
	const [email, setEmail] = useState(boot.auth.email);

	// `index_auth_personal` (required fields, `changePersonalData`).
	const save = async () => {
		setBusy(true);
		try {
			const reply = await rpcText("Pref_Prefs", "changepersonaldata", {
				full_name: fullName,
				email,
			});
			if (reply.startsWith("ERROR: ")) notify(reply.replace("ERROR: ", ""), NOTIFY_ERROR);
			else notify(reply, NOTIFY_INFO);
			await onChanged();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	return (
		<div className="prefsForm">
			<fieldset>
				<label>{__("Full name:")}</label>
				<input required value={fullName} onChange={(e) => setFullName(e.target.value)} />
			</fieldset>
			<fieldset>
				<label>{__("Email:")}</label>
				<input required value={email} onChange={(e) => setEmail(e.target.value)} />
			</fieldset>
			<hr />
			<button className="alt-primary" disabled={busy} onClick={() => void save()}>
				<i className="material-icons">save</i> {__("Save")}
			</button>
		</div>
	);
}

function PasswordForm({boot, busy, setBusy}: {
	boot: PrefsBoot;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	const [oldPw, setOldPw] = useState("");
	const [newPw, setNewPw] = useState("");
	const [confirmPw, setConfirmPw] = useState("");
	const [message, setMessage] = useState("");

	// `index_auth_password` (`changepassword`; the `^[^<>]+` regexp).
	const save = async () => {
		if (!oldPw || !newPw || !confirmPw) {
			setMessage(__("All fields are required."));
			return;
		}
		if (/[<>]/.test(newPw) || /[<>]/.test(confirmPw)) {
			setMessage(__("Password contains disallowed characters."));
			return;
		}
		setBusy(true);
		setMessage("");
		try {
			const reply = await rpcText("Pref_Prefs", "changepassword", {
				old_password: oldPw,
				new_password: newPw,
				confirm_password: confirmPw,
			});
			// The classic renders the reply (with "ERROR: " stripped) into the
			// inline infobox either way — kept.
			setMessage(reply.replace("ERROR: ", ""));
			if (!reply.startsWith("ERROR: ")) {
				setOldPw("");
				setNewPw("");
				setConfirmPw("");
			}
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	if (!boot.auth.internal)
		return (
			<div className="alert alert-info">
				{__("Authentication module used for this session (<b>%s</b>) does not provide an ability to set passwords.")
					.replace("%s", `<b>${boot.auth.module}</b>`)}
			</div>
		);

	return (
		<div className="prefsForm">
			<fieldset>
				<label>{__("Old password:")}</label>
				<input type="password" required value={oldPw} onChange={(e) => setOldPw(e.target.value)} />
			</fieldset>
			<fieldset>
				<label>{__("New password:")}</label>
				<input type="password" required value={newPw} onChange={(e) => setNewPw(e.target.value)} />
			</fieldset>
			<fieldset>
				<label>{__("Confirm password:")}</label>
				<input type="password" required value={confirmPw} onChange={(e) => setConfirmPw(e.target.value)} />
			</fieldset>
			<hr />
			<button className="alt-primary" disabled={busy} onClick={() => void save()}>
				<i className="material-icons">security</i> {__("Change password")}
			</button>
			{message && <div className="alert alert-info" style={{margin: "10px 0 0"}}>{message}</div>}
		</div>
	);
}

function AppPasswordsPane({boot, onChanged, busy, setBusy}: {
	boot: PrefsBoot;
	onChanged: () => Promise<void>;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	const [selected, setSelected] = useState<Set<number>>(new Set());
	const rows = boot.auth.app_passwords;

	const toggle = (id: number) =>
		setSelected((old) => {
			const next = new Set(old);
			if (next.has(id)) next.delete(id);
			else next.add(id);
			return next;
		});

	// `Helpers.AppPasswords.generate`: prompt for a title, then generate —
	// the reply is the HTML alert (with the plaintext password in a
	// `<strong>`) plus the refreshed list; React reads the password out of
	// the reply and refetches the list from the bootstrap.
	const generate = async () => {
		const title = window.prompt(__("Password description:"));
		if (!title) return;
		setBusy(true);
		try {
			const reply = await rpcText("Pref_Prefs", "generateapppassword", {title});
			const m = reply.match(/<strong>(.*?)<\/strong>/);
			await onChanged();
			notify(
				__("Generated password %s for %s. Please remember it for future reference.")
					.replace("%s", (m?.[1] ?? "").replace(/&/g, "&amp;"))
					.replace(/%s$/, title),
				NOTIFY_INFO,
			);
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	// `Helpers.AppPasswords.removeSelected`.
	const remove = async () => {
		if (selected.size === 0) {
			window.alert(__("No passwords selected."));
			return;
		}
		if (!window.confirm(__("Remove selected app passwords?"))) return;
		setBusy(true);
		try {
			await rpcText("Pref_Prefs", "deleteapppasswords", {ids: [...selected]});
			setSelected(new Set());
			await onChanged();
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	return (
		<div className="prefsForm">
			<div className="alert alert-info">
				{__("Separate passwords used for API clients. Required if you enable OTP.")}
			</div>
			<table className="appPasswordList">
				<thead>
					<tr>
						<th></th>
						<th>{__("Description")}</th>
						<th>{__("Created")}</th>
						<th>{__("Last used")}</th>
					</tr>
				</thead>
				<tbody>
					{rows.map((r) => (
						<tr key={r.id}>
							<td>
								<input type="checkbox" checked={selected.has(r.id)} onChange={() => toggle(r.id)} />
							</td>
							<td>{r.title}</td>
							<td>{r.created}</td>
							<td>{r.last_used}</td>
						</tr>
					))}
				</tbody>
			</table>
			<hr />
			<button className="alt-primary" disabled={busy} onClick={() => void generate()}>
				<i className="material-icons">add</i> {__("Generate password")}
			</button>{" "}
			<button className="alt-danger" disabled={busy} onClick={() => void remove()}>
				<i className="material-icons">delete</i> {__("Remove selected")}
			</button>
		</div>
	);
}

function OtpPane({boot, onChanged, busy, setBusy}: {
	boot: PrefsBoot;
	onChanged: () => Promise<void>;
	busy: boolean;
	setBusy: (b: boolean) => void;
}) {
	const [password, setPassword] = useState("");
	const [code, setCode] = useState("");
	const otp = boot.auth.otp;

	const save = async (method: "otpenable" | "otpdisable") => {
		setBusy(true);
		try {
			const reply = await rpcText("Pref_Prefs", method, method === "otpenable" ? {password, otp: code} : {password});
			if (reply.startsWith("ERROR:")) {
				notify(reply.replace("ERROR:", ""), NOTIFY_ERROR);
			} else {
				await onChanged();
			}
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	if (!boot.auth.internal)
		return (
			<div className="alert alert-info">
				{__("OTP is only available when using <b>auth_internal</b> authentication module.")}
			</div>
		);

	if (otp.enabled)
		return (
			<div className="prefsForm">
				<div className="alert alert-warning">
					{__("One time passwords are currently enabled. Enter your current password below to disable.")}
				</div>
				<fieldset>
					<label>{__("Your password:")}</label>
					<input type="password" required value={password} onChange={(e) => setPassword(e.target.value)} />
				</fieldset>
				<hr />
				<button className="alt-danger" disabled={busy} onClick={() => void save("otpdisable")}>
					<i className="material-icons">lock_open</i> {__("Disable OTP")}
				</button>
			</div>
		);

	return (
		<div className="prefsForm">
			{otp.qrcode && (
				<img src={otp.qrcode} alt="OTP QR code" className="otpQr" />
			)}
			<div className="alert alert-info">
				{__("You will need to generate app passwords for API clients if you enable OTP.")}
			</div>
			<fieldset>
				<label>{__("OTP secret:")}</label>
				<code>{otp.secret ?? ""}</code>
			</fieldset>
			<fieldset>
				<label>{__("Your password:")}</label>
				<input type="password" required value={password} onChange={(e) => setPassword(e.target.value)} />
			</fieldset>
			<fieldset>
				<label>{__("Verification code:")}</label>
				<input autoComplete="off" required value={code} onChange={(e) => setCode(e.target.value)} />
			</fieldset>
			<hr />
			<button className="alt-primary" disabled={busy} onClick={() => void save("otpenable")}>
				<i className="material-icons">lock</i> {__("Enable OTP")}
			</button>
		</div>
	);
}

// ---------------------------------------------------------------------------
// The "Plugins" pane — `index_plugins` + the classic's `Helpers.Plugins`
// (checkbox list over `getpluginslist`, saved with `setplugins`).
// ---------------------------------------------------------------------------

function PluginsPane({busy, setBusy}: {busy: boolean; setBusy: (b: boolean) => void}) {
	const [plugins, setPlugins] = useState<PluginRow[] | null>(null);
	const [error, setError] = useState("");
	const [enabled, setEnabled] = useState<Set<string>>(new Set());

	useEffect(() => {
		void (async () => {
			try {
				const data = await rpc<{plugins: PluginRow[]; is_admin: boolean}>(
					"Pref_Prefs",
					"getpluginslist",
				);
				setPlugins(data.plugins);
				setEnabled(new Set(data.plugins.filter((p) => p.user_enabled).map((p) => p.name)));
				setError("");
			} catch (e) {
				setError(String(e));
			}
		})();
	}, []);

	// `Helpers.Plugins.enableSelected`: post every non-system checkbox value;
	// on success the classic asks "Selected plugins have been enabled.
	// Reload?" and reloads — React refetches the list.
	const save = async () => {
		setBusy(true);
		try {
			const names = plugins!.filter((p) => !p.is_system).map((p) => p.name);
			await rpcText("Pref_Prefs", "setplugins", {
				plugins: names.filter((n) => enabled.has(n)),
			});
			if (window.confirm(__("Selected plugins have been enabled. Reload?"))) {
				const data = await rpc<{plugins: PluginRow[]; is_admin: boolean}>("Pref_Prefs", "getpluginslist");
				setPlugins(data.plugins);
				setEnabled(new Set(data.plugins.filter((p) => p.user_enabled).map((p) => p.name)));
			}
		} catch (e) {
			notify(String(e), NOTIFY_ERROR);
		} finally {
			setBusy(false);
		}
	};

	if (error) return <div className="text-error">{__("Error while loading plugins list: %s.").replace("%s", error)}</div>;
	if (!plugins) return <div className="text-center">{__("Loading, please wait...")}</div>;

	return (
		<div className="prefsForm">
			<ul className="prefsPluginList">
				{plugins.map((p) => (
					<li key={p.name} className={"pluginRow" + (p.is_system ? " system" : "")}>
						<label className="checkbox">
							<input
								type="checkbox"
								checked={p.user_enabled || p.system_enabled}
								disabled={p.is_system}
								onChange={() =>
									setEnabled((old) => {
										const next = new Set(old);
										if (next.has(p.name)) next.delete(p.name);
										else next.add(p.name);
										return next;
									})
								}
							/>
						</label>
						<span className="name">{p.name}:</span>{" "}
						<span className="description">{p.description}</span>
						{p.more_info && (
							<a className="alt-info" href={p.more_info} target="_blank" rel="noreferrer">
								<i className="material-icons">help</i>
							</a>
						)}
						<div className="version text-muted">{p.version}</div>
					</li>
				))}
			</ul>
			<div className="prefsSaveBar">
				<a className="alt-info" href="https://tt-rss.org/docs/Plugins.html" target="_blank" rel="noreferrer">
					<i className="material-icons">help</i> {__("More info")}
				</a>
				<button className="alt-primary" disabled={busy} onClick={() => void save()}>
					<i className="material-icons">check</i> {__("Enable selected")}
				</button>
			</div>
		</div>
	);
}
