/**
 * The main toolbar — the classic shell's flex row (index.php #toolbar):
 * logo, the headlines toolbar sections (order 10/20, passed as `center`),
 * and the Actions dropdown (.action-chooser, App.onActionSelected qmc*).
 */
import {useState, type ReactNode} from "react";
import {__} from "../i18n";

interface Props {
	onAction: (action: string) => void;
	/** the #toolbar-headlines + #toolbar-main sections (phase 2) */
	center?: ReactNode;
	/** the HOOK_MAIN_TOOLBAR_BUTTON plugins' buttons (phase 5),
	    server-rendered (e.g. the toggle-sidebar chevron). */
	pluginButtons?: string;
}

export function Toolbar({onAction, center, pluginButtons}: Props) {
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
			{center}
			{pluginButtons && (
				<span className="toolbarPlugins" dangerouslySetInnerHTML={{__html: pluginButtons}} />
			)}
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
							{item(__("Mark all feeds as read"), "qmcCatchupAll", "ca")}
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
