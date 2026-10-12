/**
 * i18n shim: mirrors the classic client's global `__`/`ngettext`
 * (tt-rss/js/common.js → App.l10n). The gettext catalog is not wired yet —
 * English source strings pass through (a later phase loads the .js catalogs
 * the same way the classic client does).
 */
export function __(msgid: string): string {
	return msgid;
}

export function ngettext(singular: string, plural: string, n: number): string {
	return __(n > 1 ? plural : singular);
}
