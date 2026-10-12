/**
 * The main toolbar — the Actions dropdown of the classic shell
 * (index.php .action-chooser, App.onActionSelected qmc* actions).
 * Headline-related controls (view mode, sort, catchup) land with phase 2.
 */
import {useState} from "react";
import {__} from "../i18n";

interface Props {
	onAction: (action: string) => void;
}

export function Toolbar({onAction}: Props) {
	const [open, setOpen] = useState(false);

	const item = (label: string, action: string, key: string) => (
		<div
			key={key}
			className="menuItem"
			onClick={() => {
				setOpen(false);
				onAction(action);
			}}
		>
			{label}
		</div>
	);

	return (
		<div id="toolbar" className="toolbar">
			<a className="toolbarLogo" href="../" title={__("Classic UI")}>
				<span className="logoTitle">tt-rss</span>
			</a>
			<span className="toolbarSpacer"></span>
			<div className="actionChooser">
				<button className="actionButton" onClick={() => setOpen((v) => !v)} title={__("Actions...")}>
					<span>☰</span>
				</button>
				{open && (
					<>
						<div
							className="menuBackdrop"
							onClick={() => setOpen(false)}
							onContextMenu={(e) => {
								e.preventDefault();
								setOpen(false);
							}}
						/>
						<div className="feedMenu toolbarMenu">
							{item(__("Preferences..."), "qmcPrefs", "p")}
							{item(__("Search..."), "qmcSearch", "s")}
							{item(__("Search feeds..."), "qmcFilterFeeds", "sf")}
							<div className="menuSep"></div>
							{item(__("Subscribe to feed..."), "qmcAddFeed", "af")}
							{item(__("Edit this feed..."), "qmcEditFeed", "ef")}
							{item(__("Unsubscribe"), "qmcRemoveFeed", "rf")}
							<div className="menuSep"></div>
							{item(__("Keyboard shortcuts help"), "qmcHKhelp", "hk")}
							<div className="menuSep"></div>
							{item(__("Logout"), "qmcLogout", "lo")}
						</div>
					</>
				)}
			</div>
		</div>
	);
}
