/**
 * The classic hotkey engine (tt-rss/js/App.js hotkeyHandler /
 * keyeventToAction / getActionByHotkeySequence). The sequence map comes
 * from the server — `RPC/sanityCheck` → `init-params.hotkeys`
 * (`[prefixes, map]`, the port's `RPC::get_hotkeys_map` + the HOOK_HOTKEY_MAP
 * chain), so pref/plugin changes (hotkeys_swap_jk, …) are honored.
 */
import {useEffect, useRef, useState} from "react";
import {rpc} from "./api";

export interface HotkeyMap {
	prefixes: string[];
	actions: Record<string, string>; // sequence -> action name
}

/** The sanityCheck bootstrap (the classic's App.init sanity xhr). */
export async function loadHotkeyMap(): Promise<HotkeyMap | null> {
	try {
		const reply = await rpc<{["init-params"]?: {hotkeys?: [string[], Record<string, string>]}}>(
			"RPC",
			"sanityCheck",
			{
				clientTzOffset: new Date().getTimezoneOffset() * 60,
				hasSandbox: "sandbox" in document.createElement("iframe"),
				clientLocation: window.location.href,
			},
		);
		const h = reply["init-params"]?.hotkeys;
		return h ? {prefixes: h[0], actions: h[1]} : null;
	} catch {
		return null;
	}
}

const TEXT_INPUTS = new Set([
	"text", "password", "email", "search", "tel", "url", "number", "date",
	"datetime-local", "month", "time", "week",
]);

interface Options {
	map: HotkeyMap;
	/** action name -> handler (absent = unsupported in this port) */
	actions: Record<string, (e: KeyboardEvent) => void>;
	/** the classic's combined-mode `{C}`-prefixed sequences */
	combinedMode?: boolean;
}

/** Wire the global keydown listener (App.initSecondStage's document.onkeydown).
    Returns the current prefix for the #cmdline indicator. */
export function useHotkeys({map, actions, combinedMode = true}: Options): string {
	const prefix = useRef<string | false>(false);
	const timeout = useRef<number>(0);
	const [cmdline, setCmdline] = useState("");

	useEffect(() => {
		const onKey = (e: KeyboardEvent) => {
			// the classic ignores text inputs (App.hotkeyHandler's guard)
			const t = e.target as HTMLElement;
			if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.isContentEditable)) {
				if (TEXT_INPUTS.has(((t as HTMLInputElement).type || "text").toLowerCase()) || t.tagName === "TEXTAREA") return;
			}

			if (e.key === "Escape") {
				prefix.current = false;
				setCmdline("");
			}

			if (!prefix.current && map.prefixes.includes(e.key)) {
				prefix.current = e.key;
				setCmdline(e.key);
				window.clearTimeout(timeout.current);
				timeout.current = window.setTimeout(() => {
					prefix.current = false;
					setCmdline("");
				}, 3 * 1000);
				e.stopPropagation();
				return;
			}

			// hotkey name: printable char (keypress path) or (keycode) with
			// the classic's *^+% modifier notation (keydown path)
			let name: string;
			const printable =
				e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey;
			if (printable) {
				name = e.key;
			} else {
				name = `(${e.keyCode})`;
				if (e.shiftKey) name = "*" + name;
				if (e.ctrlKey) name = "^" + name;
				if (e.altKey) name = "+" + name;
				if (e.metaKey) name = "%" + name;
			}

			let full = prefix.current ? prefix.current + " " + name : name;
			prefix.current = false;
			setCmdline("");

			let action = map.actions[full];
			// mode-specific sequence (the classic's {C}/(3) retry)
			if (!action) {
				full = (combinedMode ? "{C}" : "{3}") + full;
				action = map.actions[full];
			}

			const fn = action ? actions[action] : undefined;
			if (fn) {
				fn(e);
				e.stopPropagation();
				e.preventDefault();
			}
		};

		window.addEventListener("keydown", onKey);
		return () => {
			window.removeEventListener("keydown", onKey);
			window.clearTimeout(timeout.current);
		};
	}, [map, actions, combinedMode]);

	return cmdline;
}
