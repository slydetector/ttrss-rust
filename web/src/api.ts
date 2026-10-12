/**
 * RPC transport: form-encoded POST to the classic backend.php (one level
 * above this app) — the exact protocol of the frozen Dojo UI's `xhr.json`
 * helper (tt-rss/js/common.js): `op`/`method` form fields, JSON response.
 *
 * The csrf token cannot be PHP-embedded (this app is static), so it comes
 * from the port's bootstrap route `GET <base>/web/csrf.json`.
 */
const BACKEND = "../backend.php";

let csrf = "";

/** the session csrf token (set by initCsrf) — for non-`rpc` requests */
export function csrfToken(): string {
	return csrf;
}

/** Fetch the session's csrf token; call once before any mutating RPC. */
export async function initCsrf(): Promise<void> {
	const res = await fetch("csrf.json", {credentials: "same-origin"});
	if (!res.ok) throw new Error(`csrf bootstrap failed: HTTP ${res.status}`);
	const data = (await res.json()) as {csrf_token: string};
	csrf = data.csrf_token;
}

/** Scalar values encode as-is; arrays append one form field per element
    (the classic's repeated-key params, e.g. `ids[]`). */
export type RpcParams = Record<
	string,
	string | number | boolean | (string | number)[] | null | undefined
>;

let seq = 0;

/** One RPC call, mirroring the classic xhr.json (form encoding, JSON reply). */
export async function rpc<T = unknown>(
	op: string,
	method: string,
	params: RpcParams = {},
): Promise<T> {
	const body = new URLSearchParams();
	body.set("op", op);
	body.set("method", method);
	for (const [key, value] of Object.entries(params)) {
		if (value === null || value === undefined) continue;
		if (Array.isArray(value)) for (const v of value) body.append(key, String(v));
		else body.set(key, String(value));
	}
	body.set("csrf_token", csrf);
	body.set("seq", String(++seq));

	const res = await fetch(BACKEND, {
		method: "POST",
		credentials: "same-origin",
		headers: {"Content-Type": "application/x-www-form-urlencoded"},
		body,
	});
	if (!res.ok) throw new Error(`rpc ${op}/${method} failed: HTTP ${res.status}`);
	return (await res.json()) as T;
}

/** Same wire protocol as [`rpc`], but returns the raw body — for the
    text/html methods (e.g. `Pref_Prefs::saveconfig` returns the plain
    message `PREFS_NEED_RELOAD` / "The configuration was saved."; the
    classic's `xhr.post` reads the body as text). */
export async function rpcText(
	op: string,
	method: string,
	params: RpcParams = {},
): Promise<string> {
	const body = new URLSearchParams();
	body.set("op", op);
	body.set("method", method);
	for (const [key, value] of Object.entries(params)) {
		if (value === null || value === undefined) continue;
		if (Array.isArray(value)) for (const v of value) body.append(key, String(v));
		else body.set(key, String(value));
	}
	body.set("csrf_token", csrf);
	body.set("seq", String(++seq));

	const res = await fetch(BACKEND, {
		method: "POST",
		credentials: "same-origin",
		headers: {"Content-Type": "application/x-www-form-urlencoded"},
		body,
	});
	if (!res.ok) throw new Error(`rpc ${op}/${method} failed: HTTP ${res.status}`);
	return res.text();
}
