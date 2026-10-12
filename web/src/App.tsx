import {useEffect, useState} from "react";
import {initCsrf, rpc} from "./api";
import {__} from "./i18n";

type Status =
	| {kind: "loading"}
	| {kind: "ok"; feedCount: number}
	| {kind: "error"; message: string};

export default function App() {
	const [status, setStatus] = useState<Status>({kind: "loading"});

	useEffect(() => {
		// Phase 0 transport smoke: bootstrap the csrf token, then make one
		// real read-only RPC (getAllCounters, same call the classic UI makes
		// at startup) to prove auth + csrf + encoding + JSON end to end.
		(async () => {
			try {
				await initCsrf();
				const data = await rpc<{
					counters: {counter: number; id: string | number}[];
				}>("RPC", "getAllCounters", {
					feed_id_count: -1,
					label_id_count: -1,
				});
				const feeds = data.counters.find((c) => c.id === "subscribed-feeds");
				setStatus({kind: "ok", feedCount: feeds?.counter ?? 0});
			} catch (e) {
				setStatus({kind: "error", message: String(e)});
			}
		})();
	}, []);

	return (
		<div id="app-shell">
			<header id="app-header">
				<strong>Tiny Tiny RSS</strong>
				<span>{__("(React UI — phase 0)")}</span>
				<a href="../" title={__("Classic Dojo UI")}>
					{__("classic UI")}
				</a>
				<span className="status">
					{status.kind === "loading" && __("connecting…")}
					{status.kind === "ok" &&
						__("RPC OK — %d feeds").replace("%d", String(status.feedCount))}
					{status.kind === "error" && `RPC error: ${status.message}`}
				</span>
			</header>
		</div>
	);
}
