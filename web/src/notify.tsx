/**
 * Toast notifications — mirrors the classic `Notify` (tt-rss/js/common.js):
 * a single toast (not a stack), 5 s auto-close, info/error kinds, close icon.
 */
import {useEffect, useState} from "react";
import {__} from "./i18n";

export const NOTIFY_GENERIC = 0;
export const NOTIFY_INFO = 1;
export const NOTIFY_ERROR = 2;

interface Toast {
	msg: string;
	kind: number;
}

let push: ((t: Toast | null) => void) | null = null;

/** Call from anywhere: `notify("…")` / `notify("…", NOTIFY_ERROR)`. */
export function notify(msg: string, kind: number = NOTIFY_INFO): void {
	push?.({msg, kind});
}

export function Notify() {
	const [toast, setToast] = useState<Toast | null>(null);

	useEffect(() => {
		push = setToast;
		return () => {
			push = null;
		};
	}, []);

	useEffect(() => {
		if (!toast) return;
		const t = window.setTimeout(() => setToast(null), 5000);
		return () => window.clearTimeout(t);
	}, [toast]);

	if (!toast) return <div id="notify" className="notify"></div>;

	const cls =
		toast.kind === NOTIFY_ERROR ? "notify notify_error" : toast.kind === NOTIFY_GENERIC ? "notify" : "notify notify_info";

	return (
		<div id="notify" className={`${cls} visible`}>
			<i className={`icon-notify ${toast.kind === NOTIFY_ERROR ? "icon-error" : "icon-info"}`}></i>
			<span className="msg">{__(toast.msg)}</span>
			<i
				className="icon-close"
				title={__("Click to close")}
				onClick={() => setToast(null)}
			></i>
		</div>
	);
}
