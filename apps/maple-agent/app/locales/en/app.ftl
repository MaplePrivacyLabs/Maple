# Source catalog. Keep message IDs stable; never translate protocol or element IDs.
settings-language = Language
settings-language-description = Changes apply immediately. Text not yet translated remains in English.
# $language is the native name of the resolved system language.
settings-language-system = System ({ $language })
language-name = English
update-confirmation-title = Restart Maple to update?
# $version is the target application version, not translated.
update-confirmation-title-version = Restart Maple to install v{ $version }?
update-confirmation-detail = This stops running tasks and remote access on this computer. Editors using Maple must reconnect after the update.
update-confirmation-later = Later
update-confirmation-restart = Restart to Update

# General settings and shared settings navigation.
settings-defaults = Defaults
settings-chat-appearance = Chat appearance
settings-editing = Editing
settings-voice = Voice
settings-appearance = Theme
settings-appearance-mode = Mode
settings-mode-description = System follows your device’s appearance.
settings-mode-light = Light
settings-mode-dark = Dark
settings-light-theme-description = Choose the theme to use in light mode.
settings-dark-theme-description = Choose the theme to use in dark mode.
settings-appearance-change-theme = Change theme
settings-chat-font = Chat font
settings-text-size = Text size
settings-text-size-description = Size of conversation and composer text. Sidebar and buttons stay Manrope.
settings-tool-details = Show tool call details
settings-tool-details-description = Tool cards include their input and output payloads.
settings-notifications = Desktop notifications
settings-notifications-description = Notify when a task finishes or needs your input while the window is not focused.
settings-password-details = Show task details in password mode
settings-password-details-description = Include task titles and questions in desktop notifications. Your operating system may retain this text after Maple quits.
settings-reduce-motion = Reduce motion
settings-reduce-motion-description = Hold spinners and pulsing dots still and skip reveal animations.
settings-tool-summaries = Summarize tool calls
settings-tool-summaries-description = Completed tool calls with long output get a one-line summary on their cards.
settings-steer-active-run-messages = Steer messages into active runs
settings-steer-active-run-messages-description = While a task is working, Enter and Send steer new messages into the current turn instead of queueing them for the next turn.
settings-composer-vim = Vim mode in composer
settings-composer-vim-description = Use Normal, Insert, and Visual editing modes in the main chat composer. Other text fields stay unchanged.
settings-application-vim = Vim navigation across the app
settings-application-vim-description = Navigate stable sidebar, transcript, dialog, and Settings targets. Ordinary text fields still edit normally.
settings-speech-voice = Speech voice
settings-speech-voice-description = The voice that reads messages aloud.
settings-speech-speed = Speech speed
settings-speech-speed-description = How fast messages are read aloud.
settings-preview = Live preview
settings-preview-assistant = Assistant
settings-preview-you = You
settings-preview-text = Clear, comfortable text makes longer conversations easier to follow.
settings-preview-bold = Bold should look crisp, not blurry.
settings-preview-reply = This size feels just right.
settings-notification-test-title = Desktop notifications on
# $time is the local time as HH:MM.
settings-notification-test-body = You will see alerts like this at { $time }.
settings-section-general = General
settings-section-appearance = Appearance
settings-section-account = Account & Security
settings-section-usage = Usage
settings-section-billing = Plan & Billing
settings-section-developer = Developer & API
settings-section-shortcuts = Keyboard Shortcuts
settings-section-integrations = Integrations
settings-section-tools = Tools
settings-section-remote = Remote computers
settings-section-about = About
settings-group-workspace = Workspace
settings-group-connections = Connections
settings-group-account = Account & System
settings-filter-placeholder = Filter settings…
settings-filter-empty = No matching sections.
# Hidden filter terms per section: former page names and the controls that moved there. Comma-separated, matched as plain substrings.
settings-keywords-general = defaults, language, notifications, vim, voice, speech, agent instructions, system prompt, command line, cli, maple-agent
settings-keywords-appearance = theme, appearance, auto, dark, light, system, cloud, graphite, dracula, carbon, titanium, mecha, patina, steel, olive, enamel, gilded, motion, font, text size, tool details, summaries, christmas
settings-keywords-shortcuts = keyboard, bindings, hotkeys
settings-keywords-integrations = mcp, servers, coding agents, computer use, custom server
settings-keywords-tools = web, python, terminal, shell, files, read, write, edit, search
settings-keywords-developer = api, acp, keys, local api, proxy, editors, credits
settings-keywords-remote = pairing, computers, devices
settings-keywords-account = privacy, security, password, sign out, encryption, local data, delete account, profile
settings-keywords-usage = usage, meter, quota, limit, reset, credits
settings-keywords-billing = plan, subscription, credits, upgrade, pro, max, team, payment, invite, referral, referrals, friends, rewards
settings-keywords-about = version, update, log, logs, diagnostics, support, troubleshooting
settings-general-subtitle = Task defaults, language, notifications, editing modes, voice, and agent instructions.
settings-appearance-subtitle = Theme, motion, conversation typography, and transcript display.
settings-notifications-heading = Notifications
settings-theme-motion = Theme & motion
settings-transcript = Transcript
settings-developer-tabs = Developer sections
settings-developer-subtitle = OpenAI-compatible local API, account keys, and ACP client setup.
settings-account-profile = Profile
settings-account-security-group = Password & session
settings-account-subtitle = Identity, sign-in credentials, local data protection, and account management.
settings-usage-subtitle = How much of this month's plan you have used, and your extra credits.
settings-usage-extra-credits = Extra credits
settings-usage-what-counts = Tasks count toward your plan until it resets; extra credits are used once the plan allowance runs out.
settings-usage-manage-plan = Manage plan
settings-usage-manage-plan-description = Change plans, manage the subscription, or buy more credits.
settings-billing-subtitle = Subscription, plans on sale, and prepaid API credits.
settings-about-subtitle = Application version, updates, and diagnostic logs.
settings-diagnostics = Diagnostics
settings-diagnostics-log = Diagnostic log
settings-diagnostics-log-description = Plaintext operational logs stored on this computer for troubleshooting.
settings-diagnostics-show-log = Show log file
settings-diagnostics-copy-details = Copy details
settings-diagnostics-log-missing = No diagnostic log file was found on this computer yet.
settings-shortcuts-subtitle = Search and customize built-in keyboard bindings.
settings-back = Back
settings-title = Settings
settings-sections = Settings sections
settings-theme-label-system = System
settings-theme-label-dark = Graphite
settings-theme-label-light = Cloud
settings-theme-label-mecha = Mecha
settings-theme-label-dracula = Dracula
settings-theme-label-carbon = Carbon
settings-theme-label-titanium = Titanium
settings-theme-label-patina = Patina
settings-theme-label-steel = Steel
settings-theme-label-olive = Olive
settings-theme-label-enamel = Enamel
settings-theme-label-gilded = Gilded
settings-theme-label-christmas = Christmas
settings-theme-label-christmas-light = { settings-theme-label-christmas }
christmas-invite = Add a little holiday cheer?
christmas-try = Try Christmas
christmas-pause = Pause snowfall
christmas-resume = Resume snowfall
settings-font-label-system = System
settings-font-label-manrope = Manrope
settings-font-label-geist = Geist
settings-font-label-serif = Serif
settings-font-note-system = The familiar interface font for your device.
settings-font-note-manrope = Maple's brand face, with a compact modern feel.
settings-font-note-geist = A lighter grotesque that pairs with Geist Mono.
settings-font-note-serif = A traditional reading style with distinct letterforms.
settings-voice-neutral-female = Neutral — Female
settings-voice-neutral-male = Neutral — Male
settings-voice-casual-female = Casual — Female
settings-voice-casual-male = Casual — Male
settings-voice-cheerful-female = Cheerful — Female
settings-voice-ar-male = Arabic-accented — Male
settings-voice-de-female = German-accented — Female
settings-voice-de-male = German-accented — Male
settings-voice-es-female = Spanish-accented — Female
settings-voice-es-male = Spanish-accented — Male
settings-voice-fr-female = French-accented — Female
settings-voice-fr-male = French-accented — Male
settings-voice-hi-female = Hindi-accented — Female
settings-voice-hi-male = Hindi-accented — Male
settings-voice-it-female = Italian-accented — Female
settings-voice-it-male = Italian-accented — Male
settings-voice-nl-female = Dutch-accented — Female
settings-voice-nl-male = Dutch-accented — Male
settings-voice-pt-female = Portuguese-accented — Female
settings-voice-pt-male = Portuguese-accented — Male

# Settings pages
settings-settings-add-instructions-for-every-task = Add instructions for every task…
settings-settings-search-by-command-context-or-shortcut = Search by command, context, or shortcut…
settings-settings-this-integration-is-not-ready-to-enable-on-this-device = This integration is not ready to enable on this device.
settings-settings-this-integration-does-not-need-setup-on-this-device = This integration does not need setup on this device.
settings-settings-enter-a-new-value = Enter a new value
settings-settings-my-server = My server
settings-settings-what-this-server-helps-the-agent-do = What this server helps the agent do
settings-settings-enter-a-server-name = Enter a server name
settings-settings-enter-the-server-url = Enter the server URL
settings-settings-enter-the-server-command = Enter the server command
settings-settings-clear-each-saved-http-header-before-switching-to-standard-io = Clear each saved HTTP header before switching to Standard IO.
settings-settings-saved-new-tasks-use-these-instructions = Saved. New tasks use these instructions.
settings-settings-shortcut-settings-applied = Shortcut settings applied.
settings-settings-shortcut-recording-cancelled = Shortcut recording cancelled.
settings-settings-a-shortcut-can-contain-at-most-four-strokes = A shortcut can contain at most four strokes.
settings-settings-press-at-least-one-shortcut-key = Press at least one shortcut key.
settings-settings-plan-usage-unavailable = Plan usage unavailable
settings-settings-about = About
settings-settings-version = Version
settings-settings-update = Update
settings-settings-automatically-download-updates = Automatically download updates
settings-settings-download-verified-updates-in-the-background-installation-always-w = Download verified updates in the background. Installation always waits for Restart to Update.
settings-settings-retry = Retry
settings-settings-check-for-updates = Check for Updates
settings-settings-download-manually = Download manually
settings-settings-later = Later
settings-settings-keyboard-shortcuts = Keyboard Shortcuts
settings-settings-reset-all = Reset all
settings-settings-customize-the-shortcuts-maple-already-ships-this-page-does-not-ad = Customize the shortcuts Maple already ships. This page does not add commands or change what an action can do.
settings-settings-clear-the-invalid-saved-shortcut-overrides = Clear the invalid saved shortcut overrides?
settings-settings-reset = Reset
settings-settings-cancel = Cancel
settings-settings-no-shortcuts-match-this-search = No shortcuts match this search.
settings-settings-waiting-for-keys = Waiting for keys…
settings-settings-review-the-conflicts-below-before-saving = Review the conflicts below before saving.
settings-settings-press-up-to-four-keys-enter-saves-backspace-removes-the-latest-st = Press up to four keys. Enter saves, Backspace removes the latest stroke, and Escape cancels.
settings-settings-replace-conflicts = Replace conflicts
settings-settings-keep-both = Keep both
settings-settings-unbound = Unbound
settings-settings-modified = Modified
settings-settings-record = Record
settings-settings-disable = Disable
settings-agent-instructions = Agent instructions
settings-settings-save = Save
settings-settings-clear = Clear
settings-settings-integrations = Integrations
settings-settings-manage-integrations-here-enable-coding-agents-to-make-them-availa = Manage integrations here. Enabled coding agents are selected by default for new tasks. You can change their selection in each task's composer.
settings-settings-detecting-integrations = Detecting integrations…
settings-settings-no-supported-integrations-detected-on-this-device = No supported integrations detected on this device.
settings-settings-enabled = Enabled
settings-settings-disabled = Disabled
settings-settings-edit = Edit
settings-settings-remove = Remove
settings-settings-cua-team = Cua team
settings-settings-set-up = Set up
settings-settings-enable = Enable
settings-settings-edit-server = Edit server
settings-settings-name = Name
settings-settings-description = Description
settings-settings-transport = Transport
settings-settings-standard-io-stdio = Standard IO (STDIO)
settings-settings-streamable-http = Streamable HTTP
settings-settings-url = URL
settings-settings-command = Command
settings-settings-environment-values = Environment values
settings-settings-header-values = Header values
settings-settings-new-environment-values = New environment values
settings-settings-key-value-pairs-separated-by-semicolons-existing-values-use-the-c = KEY=value pairs separated by semicolons. Existing values use the choices above.
settings-settings-new-headers = New headers
settings-settings-name-value-pairs-separated-by-semicolons = Name=value pairs separated by semicolons.
settings-settings-needs-setup = Needs setup
settings-settings-not-detected = Not detected
settings-settings-ready = Ready
settings-settings-available = Available
settings-settings-detected = Detected
settings-settings-setup-required = Setup required
settings-settings-powered-by-cua-an-open-source-project-from-the = Powered by Cua, an open-source project from the
settings-settings-built-into-maple = Built into Maple
settings-settings-global = Global
settings-settings-chat = Chat
settings-settings-transcript = Transcript
settings-settings-menus = Menus
settings-settings-text-fields = Text fields
settings-settings-composer-normal = Composer — Normal
settings-settings-composer-visual = Composer — Visual
settings-settings-composer-insert = Composer — Insert
settings-settings-composer-pending-key = Composer — Pending key
settings-settings-exact-collision = Exact collision
settings-settings-prefix-collision = Prefix collision
settings-settings-same-context = same context
settings-settings-overlapping-scoped-context = overlapping scoped context
settings-settings-possibly-overlapping-context = possibly overlapping context
settings-account-current-password = Current password
settings-account-new-password = New password
settings-account-confirm-new-password = Confirm new password
settings-account-type-delete-to-continue = Type DELETE to continue
settings-account-confirmation-code = Confirmation code
settings-account-enter-the-confirmation-code-from-the-email = Enter the confirmation code from the email
settings-account-password-changed = Password changed.
settings-account-verification-email-sent-check-your-inbox = Verification email sent. Check your inbox.
settings-account-loading-account = Loading account…
settings-account-email = Email
settings-account-no-email-on-this-account = No email on this account
settings-account-sign-in-method = Sign-in method
settings-account-member-since = Member since
settings-account-sign-out = Sign out
settings-account-ends-this-session-on-this-device-your-tasks-stay-in-your-account = Ends this session on this device. Your tasks stay in your account.
settings-account-danger-zone = Danger zone
settings-account-delete-account = Delete account
settings-account-permanently-deletes-your-account-tasks-and-encrypted-data-this-ca = Permanently deletes your account, tasks, and encrypted data. This cannot be undone.
settings-account-delete-account-more = Delete account…
settings-account-delete-dialog-title = Delete account?
settings-account-this-permanently-deletes-your-account-tasks-and-encrypted-data-ty = This permanently deletes your account, tasks, and encrypted data. Type DELETE, then we email you a confirmation code.
settings-account-cancel = Cancel
settings-account-sending = Sending…
settings-account-send-confirmation-code = Send confirmation code
settings-account-confirm-deletion = Confirm deletion
settings-account-we-emailed-you-a-confirmation-code-enter-it-to-delete-the-account = We emailed you a confirmation code. Enter it to delete the account. The code expires after 24 hours.
settings-account-deleting = Deleting…
settings-account-delete-my-account = Delete my account
settings-account-change-password = Change password
settings-account-use-at-least-8-characters-other-devices-stay-signed-in = Use at least 8 characters. Other devices stay signed in.
settings-account-changing = Changing…
settings-account-verified = Verified
settings-account-unverified = Unverified
settings-account-resend-email = Resend email
settings-account-anonymous-account = Anonymous account
settings-account-this-account-has-no-email-keep-the-account-id-and-password-somewh = This account has no email. Keep the account id and password somewhere safe: they are the only way to sign in again.
settings-account-enter-your-current-password = Enter your current password
settings-account-the-new-passwords-do-not-match = The new passwords do not match
settings-account-the-new-password-must-differ-from-the-current-one = The new password must differ from the current one
settings-advanced-type-erase = Type ERASE
settings-advanced-type-erase-exactly-to-continue = Type ERASE exactly to continue.
settings-advanced-this-notice-could-not-be-dismissed-try-again = This notice could not be dismissed. Try again.
settings-advanced-changes-need-saving = Changes need saving
settings-advanced-retry-saving = Retry saving
settings-advanced-local-storage-needs-attention = Local storage needs attention
settings-advanced-dismissing = Dismissing…
settings-advanced-dismiss = Dismiss
settings-advanced-local-data = Local data
settings-advanced-encryption-on-this-computer = Encryption on this computer
settings-advanced-encryption-is-on = Encryption is on
settings-advanced-encryption-is-off = Encryption is off
settings-advanced-maple-s-copy-of-your-conversation-text-settings-and-sign-in-on-th = Maple's copy of your conversation text, settings and sign-in on this computer is encrypted with your unlock password. Maple asks for it each time it starts. Attached files and images remain unencrypted.
settings-advanced-your-conversation-text-settings-and-sign-in-are-stored-on-this-co = Your conversation text, settings and sign-in are stored on this computer, readable only by your user account. Set an unlock password to encrypt them. Attached files and images remain unencrypted.
settings-advanced-erase-this-version-s-local-data = Erase this version's local data
settings-advanced-cancel = Cancel
settings-advanced-change-password = Change unlock password…
settings-advanced-set-unlock-password = Set unlock password…
settings-advanced-remove-password = Remove password…
settings-advanced-erase-local-data = Erase local data…
settings-advanced-erase-dialog-title = Erase local data?
settings-advanced-while-maple-is-locked-your-other-computers-can-t-reach-this-one-a = While Maple is locked, your other computers can't reach this one. After a restart, open Maple and unlock it to turn remote access back on.
# $agent is an external coding agent's name, such as Codex or Grok Build, not translated.
settings-advanced-agent-keeps-its-own-copy-of-the-work-maple-hands-it = { $agent } keeps its own copy of the work Maple hands it, in its own folder, and Maple's password doesn't encrypt it.
settings-advanced-encryption-enabled-on-this-computer = Encryption enabled on this computer.
settings-advanced-your-unlock-password-was-changed = Your unlock password was changed.
settings-advanced-your-unlock-password-was-removed = Your unlock password was removed.
settings-api-credits-loading-balance = Loading balance…
settings-api-credits-balance-unavailable = Balance unavailable
settings-api-credits-enter-an-amount = Enter an amount
settings-api-credits-opened-checkout-in-your-browser-refresh-after-paying-to-see-the-n = Opened checkout in your browser. The balance updates when you come back.
settings-api-credits-opened-bitcoin-checkout-in-your-browser-credits-arrive-once-the-p = Opened Bitcoin checkout in your browser. Credits arrive once the payment confirms; the balance updates when you come back.
settings-api-credits-api-credits = API credits
settings-api-credits-extra-credit-balance = Extra credit balance
settings-api-credits-1-per-1-000-credits-extends-your-plan-when-its-included-usage-run = $1 per 1,000 credits. Extends your plan when its included usage runs out. Credits don't expire and require an active subscription to use.
settings-api-credits-custom-amount = Custom amount
settings-api-credits-buy-credits = Buy credits
settings-api-credits-pay-with-card = Pay with card
settings-api-credits-pay-with-bitcoin = Pay with Bitcoin
settings-api-credits-opening-checkout = Opening checkout…
settings-api-credits-anonymous-accounts-pay-with-bitcoin = Anonymous accounts pay with Bitcoin
settings-api-keys-key-name-for-example-cursor = Key name, for example “Cursor”
settings-api-keys-api-keys = API keys
settings-api-keys-unlock-api-access = Unlock API access
settings-api-keys-api-keys-and-credits-come-with-the-pro-max-and-team-plans = API keys and credits come with the Pro, Max, and Team plans.
settings-api-keys-see-plans = See plans
settings-api-keys-creating = Creating…
settings-api-keys-create-key = Create key
settings-api-keys-no-api-keys-yet = No API keys yet.
settings-api-keys-loading-keys = Loading keys…
settings-api-keys-api-credits = API credits
settings-api-keys-buy-more = Buy more
settings-api-keys-copy-the-key-now-for-your-privacy-it-is-not-stored-anywhere-you-c = Copy the key now. For your privacy it is not stored anywhere you can read it back.
settings-api-keys-done = Done
settings-api-keys-deleting = Deleting…
settings-api-keys-confirm-delete = Confirm delete
settings-api-keys-limits = Limits
settings-api-keys-limits-footnote = $1.00 = 1,000 credits · Monthly resets 1st UTC · $0 pauses immediately · Usage settles asynchronously.
settings-api-keys-retry-limits = Retry limits
settings-api-keys-pause-zero = Pause ($0)
settings-api-keys-remove-limits = Remove limits
settings-api-keys-save-limits = Save limits
settings-usage-show-all-usage = Show all usage
settings-billing-opened-the-subscription-portal-in-your-browser-refresh-after-maki = Opened the subscription portal in your browser. This page updates when you come back.
settings-billing-opened-the-pricing-page-in-your-browser = Opened the pricing page in your browser.
settings-billing-opened-checkout-in-your-browser-refresh-after-paying-to-see-the-n = Opened checkout in your browser. This page updates when you come back.
settings-billing-plan = Plan
settings-billing-loading-plan = Loading plan…
settings-billing-free = Free
settings-billing-no-plans-are-on-sale-right-now = No plans are on sale right now.
settings-billing-loading-plans = Loading plans…
settings-billing-choose = Choose
settings-billing-change-plan = Change plan
settings-refresh = Refresh
settings-billing-your-plan = Your plan
settings-billing-view-plans = View plans
settings-billing-choose-a-plan = Choose a plan
settings-billing-see-on-the-web = See on the web
settings-billing-active = Active
settings-billing-trial = Trial
settings-billing-payment-due = Payment due
settings-billing-canceled = Canceled
settings-billing-paid-with-bitcoin-to-change-plans-contact-support-trymaple-ai = Paid with Bitcoin. To change plans, contact support@trymaple.ai.
settings-billing-activated-with-a-subscription-pass-it-ends-on-the-date-above-with = Activated with a subscription pass. It ends on the date above without renewing.
settings-local-api-port-1-65535 = Port (1–65535)
settings-local-api-could-not-read-the-local-api-status-reconnect-to-this-computer-an = Could not read the local API status. Reconnect to this computer and try again.
settings-local-api-could-not-update-the-local-api-refresh-its-status-and-try-again = Could not update the local API. Refresh the page and try again.
settings-local-api-local-api = Local API
settings-local-api-learn-more = Learn more
settings-local-api-enable-local-api-on-this-computer = Enable local API on this computer
settings-local-api-unavailable-while-local-api-settings-are-loading-or-being-updated = Unavailable while local API settings are loading or being updated.
settings-local-api-updating-local-api-settings = Updating local API settings…
settings-local-api-port = Port
settings-local-api-copy-local-api-base-url = Copy local API base URL
settings-local-api-enter-a-port-between-1-and-65535 = Enter a port between 1 and 65535.
settings-local-api-paused = Paused
settings-local-api-starting = Starting…
settings-local-api-stopping = Stopping…
settings-local-api-could-not-start = Could not start
settings-local-api-resume = Resume
settings-local-api-retry-start = Retry start
settings-mcp-saved-value = Saved value
settings-mcp-no-saved-value = No saved value
settings-mcp-new-value = New value
settings-mcp-will-clear = Will clear
settings-mcp-keep = Keep
settings-mcp-replace = Replace
settings-mcp-clear = Clear
settings-mcp-enter-new-values-as-name-value-separated-by-semicolons = Enter new values as NAME=value, separated by semicolons.
settings-mcp-each-new-entry-needs-a-name-and-value = Each new entry needs a name and value.
settings-mcp-the-server-target-or-name-changed-replace-or-clear-each-saved-val = The server target or name changed. Replace or clear each saved value before saving.
settings-remote-not-confirmed-don-t-resend-check-again-first = Not confirmed. Don’t resend; check again first.
settings-remote-update-maple-on-both-computers-to-reconnect = Update Maple on both computers to reconnect.
settings-remote-this-version-can-t-be-updated-remotely = This version can’t be updated remotely.
settings-remote-an-update-request-is-already-in-progress-there = An update request is already in progress there.
settings-remote-the-update-isn-t-ready-there-yet = The update isn’t ready there yet.
settings-remote-no-update-is-offered-there = No update is offered there.
settings-remote-it-already-runs-this-version = It already runs this version.
settings-remote-checking-for-updates = Checking for updates…
settings-remote-checking-status = Checking status…
settings-remote-version-unknown = Version unknown
settings-remote-different-remote-protocol = Different remote protocol
settings-remote-not-reachable = Not reachable
settings-remote-update-needed = Update needed
settings-remote-checking-for-updates-more = checking for updates…
settings-remote-checking-status-more = checking status…
settings-remote-this-version-checks-for-updates-only-on-that-computer = This version checks for updates only on that computer.
settings-remote-up-to-date = Up to date
settings-remote-restart-needed = Restart needed
settings-remote-unconfirmed = Unconfirmed
settings-remote-waiting-for-it-to-acknowledge-nothing-has-started = Waiting for it to acknowledge. Nothing has started.
settings-remote-it-restarts-when-done-this-updates-on-its-own = It restarts when done. This status updates on its own.
settings-remote-it-restarts-when-done-check-again-once-it-s-back = It restarts when done. Check again once it’s back.
settings-remote-eight-character-pairing-code = Eight-character pairing code
settings-remote-this-computer-s-update-or-pairing-changed-refresh-its-status-befo = This computer’s update or pairing changed. Refresh its status before trying again.
settings-remote-sending-the-update-request = Sending the update request…
settings-remote-computer-paired-it-can-now-use-this-computer-s-projects-and-tools = Computer paired. It can now use this computer’s projects and tools.
settings-remote-enter-all-eight-characters-shown-on-the-selected-computer = Enter all eight characters shown on the selected computer.
settings-remote-computer-name = Computer name
settings-remote-use-a-computer-name-between-1-and-64-characters = Use a computer name between 1 and 64 characters.
settings-remote-sign-in-before-naming-a-remote-computer = Sign in before naming a remote computer
settings-remote-could-not-save-the-computer-name = Could not save the computer name
settings-remote-finding-computers = Finding computers…
settings-remote-updating-remote-settings = Updating remote settings…
settings-remote-preparing-pairing-code = Preparing pairing code…
settings-remote-pairing-computer = Pairing computer…
settings-remote-unpairing-computer = Unpairing computer…
settings-remote-could-not-read-the-pairing-window = Could not read the pairing window
settings-remote-computer-paired-its-projects-are-now-available-in-the-sidebar = Computer paired. Its projects are now available in the sidebar.
settings-remote-computer-unpaired = Computer unpaired.
settings-remote-computer-name-saved-other-computers-pick-it-up-when-they-refresh = Computer name saved. Other computers pick it up when they refresh devices or reconnect.
settings-remote-remote-computers = Remote computers
settings-remote-work-on-another-computer-or-allow-a-paired-computer-to-work-on-th = Work on another computer, or allow a paired computer to work on this one.
settings-remote-loading = Loading…
settings-remote-starting-waiting-for-a-connection = Starting. Waiting for a connection…
settings-remote-on-only-paired-computers-can-connect = On. Only paired computers can connect.
settings-remote-off-other-computers-can-t-connect-here = Off. Other computers can’t connect here.
settings-remote-remote-access = Remote access
settings-remote-turn-off-remote-access = Turn off remote access
settings-remote-enable-remote-access = Enable remote access
settings-remote-this-computer-s-name-on-your-other-computers = This computer’s name on your other computers.
settings-remote-rename-this-computer = Rename this computer
settings-remote-rename = Rename
settings-remote-save-computer-name = Save computer name
settings-remote-save = Save
settings-remote-cancel-rename = Cancel rename
settings-remote-cancel = Cancel
settings-remote-shown-to-your-other-computers-this-doesn-t-change-the-system-host = Shown to your other computers. This doesn’t change the system hostname.
settings-remote-pair-a-new-computer = Pair a new computer
settings-remote-show-a-one-time-code-here-then-enter-it-on-the-other-computer = Show a one-time code here, then enter it on the other computer.
settings-remote-show-pairing-code = Show pairing code
settings-remote-on-the-other-computer-choose-find-computers-select-this-one-and-e = On the other computer, choose Find computers, select this one, and enter this code.
settings-remote-cancel-pairing = Cancel pairing
settings-remote-connect-to-another-computer = Connect to another computer
settings-remote-find-computers-signed-in-to-your-account-turn-on-remote-access-th = Find computers signed in to your account. Turn on remote access there and show a pairing code.
settings-remote-refresh-devices = Refresh devices
settings-remote-find-computers = Find computers
settings-remote-search-again = Search again
settings-remote-no-new-computers-found-check-it-s-online-and-signed-in-then-searc = No new computers found. Check it’s online and signed in, then search again.
settings-remote-ready-to-pair = Ready to pair
settings-remote-show-a-pairing-code-on-this-computer-then-refresh = Show a pairing code on this computer, then refresh.
settings-remote-enter-code = Enter code
settings-remote-cancel-code-entry = Cancel code entry
settings-remote-pairing-code-from-this-computer = Pairing code from this computer
settings-remote-pair-computer = Pair computer
settings-remote-type-or-paste-its-eight-character-code-the-dash-is-optional = Type or paste its eight-character code. The dash is optional.
settings-remote-paired-computers = Paired computers
settings-remote-can-use-this-computer-s-projects-and-tools = Can use this computer’s projects and tools
settings-remote-pairing-needs-confirmation = Pairing needs confirmation
settings-remote-save-name = Save name
settings-remote-update = Update
settings-remote-check-this-computer-for-updates-again = Check this computer for updates again
settings-remote-check-again = Check again
settings-remote-confirm-previous-pairing = Confirm previous pairing
settings-remote-confirm-pairing = Confirm pairing
settings-remote-check-for-updates = Check for updates
settings-remote-rename-more = Rename…
settings-remote-unpair = Unpair
settings-remote-more = More
settings-remote-experimental-remote-update = Experimental remote update
settings-remote-experimental = Experimental
settings-remote-updating = Updating
settings-remote-updater-needs-attention = Updater needs attention

## Parameterized Settings messages
# $name is an MCP server name typed by the user.
settings-server-exists = A server named { $name } already exists
# $message is an untranslated diagnostic.
settings-shortcut-change-failed = Shortcut change failed: { $message }
# $message is an untranslated diagnostic.
settings-shortcut-invalid = Cannot use that shortcut: { $message }
# $binding-count is the number of shortcuts; $modified-count is how many were changed.
settings-shortcut-counts = { $binding-count } bindings · { $modified-count } modified
# $error is an untranslated diagnostic.
settings-shortcut-overrides-invalid = Saved shortcut overrides were not applied; Maple kept the complete default map. { $error }
# $modified-count is the number of changed shortcuts.
settings-shortcut-reset-confirm = Reset all { $modified-count } shortcut changes?
# $label is the translated name of the shortcut being recorded.
settings-shortcut-recording = Recording: { $label }
# $conflict is a translated description of the conflict; $other is the translated name of the other shortcut; $slot-id is its internal ID, not translated.
settings-shortcut-collision = { $conflict } with { $other } ({ $slot-id })
# $count is the number of conflicts.
settings-shortcut-conflicts = Shortcut conflicts: { $count }
# $shortcut is a key sequence, not translated.
settings-shortcut-default = Default: { $shortcut }
# $computer is the start of a computer ID, not translated.
settings-execution-computer = Execution computer: { $computer }. Native setup and permissions must be completed there.
# $version is a version number.
settings-integration-version = Version { $version }
# $percent is a number from 0 to 100.
settings-usage-percent = { $percent }% used
# $reset is a formatted date or a phrase such as "in 3 days".
settings-usage-resets = · Resets { $reset }
# $delete-acknowledgement is the exact text to type, not translated.
settings-delete-confirmation = Type { $delete-acknowledgement } to confirm
# $min-credit-purchase-dollars and $max-credit-purchase-dollars are whole dollar amounts.
settings-credits-amount-placeholder = Amount in dollars, ${ $min-credit-purchase-dollars } to ${ $max-credit-purchase-dollars }
# $credits is a formatted number.
settings-credits-balance = { $credits } credits
# $credits is a formatted number; $dollars is a whole dollar amount.
settings-credits-cost = { $credits } credits for ${ $dollars }
# $name is an API key name typed by the user.
settings-api-key-ready = “{ $name }” is ready
# $date is a formatted date.
settings-api-key-created = Created { $date }
# $count is the number of requests in progress.
settings-local-api-requests = { $count ->
    [one] { $count } active request
   *[other] { $count } active requests
    }
# $name is an MCP setting name, not translated.
settings-mcp-secret-required = Enter a new value for { $name } or choose Clear.
# $id is the first eight characters of a computer ID, not translated.
settings-computer-name = Computer { $id }
# $client is a version number.
settings-remote-client-version = This computer runs v{ $client }.
# $running is the formatted version that computer runs; $activity is a translated status.
settings-remote-checking = { $running } · { $activity }
# $running is the formatted version that computer runs.
settings-remote-last-seen = { $running } when last seen
# $running is the formatted version that computer runs; $target is the version on offer.
settings-remote-update-available = { $running } · { $target } available
# $running is the formatted version that computer runs; $target is the version being downloaded.
settings-remote-downloading-version = { $running } · downloading { $target }…
# $running is the formatted version that computer runs.
settings-remote-downloading = { $running } · downloading…
# $running is the formatted version that computer runs.
settings-remote-checking-updates = { $running } · checking for updates…
# $running is the formatted version that computer runs.
settings-remote-updating-status = { $running } · updating…
# $running is the formatted version that computer runs.
settings-remote-restart-needed-status = { $running } · restart needed there
# $running is the formatted version that computer runs.
settings-remote-sending-update = { $running } · sending update…
# $running is the formatted version that computer runs; $target is the version being installed.
settings-remote-updating-version = { $running } · updating to { $target }…
# $target is the installed version.
settings-remote-updated = Updated to { $target }.
# $target is the version that did not finish installing.
settings-remote-update-incomplete = The update to { $target } didn’t finish.
# $name is a computer name; $version is the target version.
settings-remote-update-confirm-title = Update { $name } to { $version }?
# $name is a computer name.
settings-remote-update-action = Update { $name }
# $name is a computer name; $version is the target version; $client-version is the version on this computer.
settings-remote-update-confirm-detail = { $name } stops its running tasks, installs { $version } and restarts. Remote access may not return; if it doesn’t, open Maple on { $name } directly. This computer stays on v{ $client-version } and won’t restart.
# $minutes and $seconds are the time left, shown as M:SS.
settings-pairing-expiry = One attempt · expires in { $minutes }:{ $seconds }
# $name is a computer name.
settings-computer-options = { $name } options

# Local encryption settings
settings-password-maple-can-t-reset-your-unlock-password-erasing-removes-the-data-s = Maple can't reset your unlock password. Erasing removes the data saved in this version's store: tasks and history, attachments, settings, sign-in, MCP secrets and this store's remote pairings. On your other computers, remove this computer from Remote computers. Backups, snapshots and previous app data remain untouched.
settings-password-current-unlock-password = Current unlock password
settings-password-enter-a-new-unlock-password = Enter a new unlock password.
settings-password-re-enter-your-new-unlock-password = Re-enter your new unlock password
settings-password-wait-for-the-current-change-to-finish = Wait for the current change to finish.
settings-password-enter-your-current-unlock-password-to-continue = Enter your current unlock password to continue.
settings-password-keep-this-passphrase-maple-could-not-confirm-the-previous-attempt = Keep this passphrase. Maple could not confirm the previous attempt. Reopen Maple to check the store before trying again.
settings-password-wait-for-your-passphrase-to-finish-generating = Wait for your passphrase to finish generating.
settings-password-generate-a-passphrase-or-enter-your-own-password = Generate a passphrase or enter your own password.
settings-password-use-between-15-and-1-024-characters-for-your-new-password = Use between 15 and 1,024 characters for your new password.
settings-password-choose-a-less-predictable-password-try-a-longer-unique-phrase = Choose a less predictable password. Try a longer, unique phrase.
settings-password-re-enter-your-new-unlock-password-in-confirm-password = Re-enter your new unlock password in Confirm password.
settings-password-the-passwords-don-t-match-re-enter-your-new-password-in-confirm-p = The passwords don't match. Re-enter your new password in Confirm password.
settings-password-cancelling-before-the-store-is-replaced = Cancelling before the store is replaced…
settings-password-the-store-is-committing-wait-for-it-to-finish = The store is committing. Wait for it to finish.
settings-password-enable-encryption = Enable encryption
settings-password-protect-saved-conversation-text-settings-and-sign-in-attached-fil = Protect saved conversation text, settings and sign-in. Attached files and images remain unencrypted on this computer.
settings-password-change-unlock-password = Change unlock password
settings-password-enter-your-current-unlock-password-then-choose-a-new-one = Enter your current unlock password, then choose a new one.
settings-password-save-password = Save password
settings-password-remove-encryption = Remove encryption
settings-password-your-local-maple-data-will-no-longer-be-encrypted-enter-your-curr = Your local Maple data will no longer be encrypted. Enter your current password to continue.
settings-password-cancel = Cancel
settings-password-new-unlock-password = New unlock password
settings-password-generate-passphrase = Generate passphrase
settings-password-generating-a-random-passphrase = Generating a random passphrase…
settings-password-couldn-t-generate-a-passphrase-try-again-or-enter-your-own-passwo = Couldn't generate a passphrase. Try again or enter your own password.
settings-password-six-random-words-save-them-in-your-password-manager-before-contin = Six random words. Save them in your password manager before continuing.
settings-password-copy-passphrase = Copy passphrase
settings-password-generate-another = Generate another
settings-password-use-my-own-password = Use my own password
settings-password-use-at-least-15-characters-a-long-unique-phrase-works-well = Use at least 15 characters. A long, unique phrase works well.
settings-password-use-between-15-and-1-024-characters = Use between 15 and 1,024 characters.
settings-password-confirm-password = Confirm password
settings-password-passwords-match = Passwords match
settings-password-passwords-don-t-match = Passwords don't match
settings-password-also-create-a-new-encryption-key = Also create a new encryption key
settings-password-use-a-new-encryption-key-if-your-old-password-and-a-copy-of-this = Use a new encryption key if your old password and a copy of this store may have been exposed. This protects this store and future writes; it cannot revoke existing copies.
settings-password-this-is-separate-from-your-maple-account-password-maple-can-t-res = This is separate from your Maple account password. Maple can't reset it.
settings-password-if-you-forget-it-you-ll-need-to-erase-this-version-s-local-data-a = If you forget it, you'll need to erase this version's local data and pair your other computers again.
settings-password-existing-backups-snapshots-and-previous-app-data-aren-t-re-encryp = Existing backups, snapshots and previous app data aren't re-encrypted.
settings-password-the-new-unlock-password-took-effect-but-maple-couldn-t-confirm-it = The new unlock password took effect, but Maple couldn't confirm its key file was synchronized. Keep both passwords until synchronization finishes.
settings-password-the-new-unlock-password-took-effect-maple-still-needs-to-synchron = The new unlock password took effect. Maple still needs to synchronize its backup key file.
settings-password-maple-opened-with-your-previous-unlock-password-keep-your-current = Maple opened with your previous unlock password. Keep your current and previous unlock passwords until the key files are synchronized.
settings-password-maple-is-open-key-file-synchronization-or-its-security-upgrade-st = Maple is open. Key-file synchronization or its security upgrade still needs attention. Your existing unlock password remains valid.
settings-password-encryption-changed-maple-still-needs-to-save-the-local-mode-chang = Encryption changed. Maple still needs to save the local mode-change notice.
settings-password-too-easy-to-guess = Too easy to guess
settings-password-could-be-stronger = Could be stronger
settings-password-strong = Strong
settings-password-enter-a-password = Enter a password
settings-password-removing-encryption = Removing encryption
settings-password-updating-your-unlock-password = Updating your unlock password
settings-password-encrypting-your-local-data = Encrypting your local data
settings-password-updating-your-local-store = Updating your local store
settings-password-unlock-password = Unlock password
# $strength is a translated strength label.
settings-password-strength = Password strength: { $strength }

# Built-in keyboard shortcut names and categories
settings-shortcut-quit-maple = Quit Maple
settings-shortcut-close-the-active-chat-surface = Close the active chat surface
settings-shortcut-new-task = New task
settings-shortcut-focus-task-search = Focus task search
settings-shortcut-toggle-sidebar = Toggle sidebar
settings-shortcut-toggle-archived-tasks = Toggle archived tasks
settings-shortcut-open-settings = Open settings
settings-shortcut-choose-project = Choose project
settings-shortcut-previous-task = Previous task
settings-shortcut-next-task = Next task
settings-shortcut-hide-maple = Hide Maple
settings-shortcut-hide-others = Hide Others
settings-shortcut-copy-transcript-selection = Copy transcript selection
settings-shortcut-select-all-transcript-text = Select all transcript text
settings-shortcut-previous-menu-item = Previous menu item
settings-shortcut-next-menu-item = Next menu item
settings-shortcut-first-menu-item = First menu item
settings-shortcut-last-menu-item = Last menu item
settings-shortcut-choose-menu-item = Choose menu item
settings-shortcut-choose-menu-item-with-space = Choose menu item with Space
settings-shortcut-close-menu = Close menu
settings-shortcut-open-submenu = Open submenu
settings-shortcut-return-to-parent-menu = Return to parent menu
settings-shortcut-delete-backward = Delete backward
settings-shortcut-delete-forward = Delete forward
settings-shortcut-move-left = Move left
settings-shortcut-move-right = Move right
settings-shortcut-select-left = Select left
settings-shortcut-select-right = Select right
settings-shortcut-select-all-text = Select all text
settings-shortcut-paste = Paste
settings-shortcut-copy = Copy
settings-shortcut-cut = Cut
settings-shortcut-move-to-line-start = Move to line start
settings-shortcut-move-to-line-end = Move to line end
settings-shortcut-move-up = Move up
settings-shortcut-move-down = Move down
settings-shortcut-select-up = Select up
settings-shortcut-select-down = Select down
settings-shortcut-undo = Undo
settings-shortcut-redo = Redo
settings-shortcut-show-character-palette = Show character palette
settings-shortcut-vim-insert-at-first-non-whitespace = Vim insert at first non-whitespace
settings-shortcut-vim-insert-at-line-end = Vim insert at line end
settings-shortcut-vim-open-line-below = Vim open line below
settings-shortcut-vim-open-line-above = Vim open line above
settings-shortcut-vim-undo = Vim undo
settings-shortcut-vim-redo = Vim redo
settings-shortcut-vim-repeat = Vim repeat
settings-shortcut-vim-cancel = Vim cancel
settings-shortcut-vim-cancel-selection = Vim cancel selection
settings-shortcut-vim-leave-insert-mode = Vim leave Insert mode
settings-shortcut-move-word-forward = Move word forward
settings-shortcut-move-word-backward = Move word backward
settings-shortcut-move-to-word-end = Move to word end
settings-shortcut-move-to-previous-word-end = Move to previous WORD end
settings-shortcut-move-to-first-non-blank = Move to first non-blank
settings-shortcut-move-to-matching-bracket = Move to matching bracket
settings-shortcut-move-to-previous-paragraph = Move to previous paragraph
settings-shortcut-move-to-next-paragraph = Move to next paragraph
settings-shortcut-repeat-last-find = Repeat last find
settings-shortcut-repeat-last-find-backward = Repeat last find backward
settings-shortcut-find-character = Find character
settings-shortcut-find-character-backward = Find character backward
settings-shortcut-move-to-before-character = Move to before character
settings-shortcut-move-to-after-character-backward = Move to after character backward
settings-shortcut-replace-with-character = Replace with character
settings-shortcut-toggle-case = Toggle case
settings-shortcut-join-lines = Join lines
settings-shortcut-toggle-linewise-visual-mode = Toggle linewise Visual mode
settings-shortcut-substitute-characters = Substitute characters
settings-shortcut-change-selection = Change selection
settings-shortcut-substitute-lines = Substitute lines
settings-shortcut-change-selected-lines = Change selected lines
settings-shortcut-change-to-line-end = Change to line end
settings-shortcut-change-selected-lines-c = Change selected lines (C)
settings-shortcut-delete-to-line-end = Delete to line end
settings-shortcut-delete-selected-lines = Delete selected lines
settings-shortcut-yank-to-line-end = Yank to line end
settings-shortcut-yank-selected-lines = Yank selected lines
settings-shortcut-delete-before-cursor = Delete before cursor
settings-shortcut-delete-selected-lines-x = Delete selected lines (X)
settings-shortcut-toggle-case-operator = Toggle case operator
settings-shortcut-lowercase-operator = Lowercase operator
settings-shortcut-uppercase-operator = Uppercase operator
settings-shortcut-uppercase-line-guu = Uppercase line (gUU)
settings-shortcut-go-to-other-end-of-selection = Go to other end of selection
settings-shortcut-lowercase-selection = Lowercase selection
settings-shortcut-uppercase-selection = Uppercase selection
settings-shortcut-delete-previous-word = Delete previous word
settings-shortcut-delete-to-line-start = Delete to line start
settings-shortcut-delete-previous-character = Delete previous character
settings-shortcut-vim-cancel-pending-key = Vim cancel pending key
settings-shortcut-move-word-left = Move word left
settings-shortcut-move-word-right = Move word right
settings-shortcut-select-word-left = Select word left
settings-shortcut-select-word-right = Select word right
settings-shortcut-delete-next-word = Delete next word
settings-shortcut-select-to-line-start = Select to line start
settings-shortcut-select-to-line-end = Select to line end
settings-shortcut-move-to-line-start-command = Move to line start (Command)
settings-shortcut-move-to-line-end-command = Move to line end (Command)
settings-shortcut-select-to-line-start-command = Select to line start (Command)
settings-shortcut-select-to-line-end-command = Select to line end (Command)
settings-shortcut-move-to-paragraph-start = Move to paragraph start
settings-shortcut-move-to-paragraph-end = Move to paragraph end
settings-shortcut-select-to-paragraph-start = Select to paragraph start
settings-shortcut-select-to-paragraph-end = Select to paragraph end
settings-shortcut-move-to-document-start = Move to document start
settings-shortcut-move-to-document-end = Move to document end
settings-shortcut-select-to-document-start = Select to document start
settings-shortcut-select-to-document-end = Select to document end
settings-shortcut-application-vim-next-item = Application Vim next item
settings-shortcut-application-vim-previous-item = Application Vim previous item
settings-shortcut-application-vim-first-item = Application Vim first item
settings-shortcut-application-vim-last-item = Application Vim last item
settings-shortcut-application-vim-activate-item = Application Vim activate item
settings-shortcut-application-vim-collapse-item = Application Vim collapse item
settings-shortcut-application-vim-expand-item = Application Vim expand item
settings-shortcut-application-vim-copy-transcript-item = Application Vim copy transcript item
settings-shortcut-application-vim-search = Application Vim search
settings-shortcut-application-vim-newest-assistant-item = Application Vim newest assistant item
settings-shortcut-application-vim-previous-assistant-item = Application Vim previous assistant item
settings-shortcut-application-vim-next-assistant-item = Application Vim next assistant item
settings-shortcut-application-vim-previous-annotation = Application Vim previous annotation
settings-shortcut-application-vim-next-annotation = Application Vim next annotation
settings-shortcut-application-vim-focus-last-composer-insertion = Application Vim focus last composer insertion
settings-shortcut-application-vim-close-or-return = Application Vim close or return
settings-shortcut-application-vim-new-task = Application Vim new task
settings-shortcut-application-vim-open-settings = Application Vim open settings
settings-shortcut-application-vim-move-to-left-region = Application Vim move to left region
settings-shortcut-application-vim-move-to-lower-region = Application Vim move to lower region
settings-shortcut-application-vim-move-to-upper-region = Application Vim move to upper region
settings-shortcut-application-vim-move-to-right-region = Application Vim move to right region
settings-shortcut-application-vim-previous-menu-item = Application Vim previous menu item
settings-shortcut-application-vim-next-menu-item = Application Vim next menu item
settings-shortcut-application-vim-first-menu-item = Application Vim first menu item
settings-shortcut-application-vim-last-menu-item = Application Vim last menu item
settings-shortcut-return-from-an-application-vim-text-field = Return from an application Vim text field
settings-shortcut-leave-composer-for-newest-assistant-item = Leave composer for newest assistant item
settings-shortcut-composer-vim-last-insertion = Composer Vim last insertion
settings-shortcut-leave-composer-for-left-region = Leave composer for left region
settings-shortcut-move-from-composer-to-lower-region = Move from composer to lower region
settings-shortcut-leave-composer-for-upper-region = Leave composer for upper region
settings-shortcut-move-from-composer-to-right-region = Move from composer to right region
settings-shortcut-move-left-h = Move left (h)
settings-shortcut-move-down-j = Move down (j)
settings-shortcut-move-up-k = Move up (k)
settings-shortcut-move-right-l = Move right (l)
settings-shortcut-move-to-first-line = Move to first line
settings-shortcut-move-to-last-line = Move to last line
settings-shortcut-move-left-arrow = Move left (arrow)
settings-shortcut-move-down-arrow = Move down (arrow)
settings-shortcut-move-up-arrow = Move up (arrow)
settings-shortcut-move-right-arrow = Move right (arrow)
settings-shortcut-inner-text-object-insert = Inner text object / insert
settings-shortcut-around-text-object-append = Around text object / append
settings-shortcut-delete-operator = Delete operator
settings-shortcut-change-operator = Change operator
settings-shortcut-yank-operator = Yank operator
settings-shortcut-toggle-visual-mode = Toggle Visual mode
settings-shortcut-delete-characters = Delete characters
settings-shortcut-paste-after = Paste after
settings-shortcut-paste-before = Paste before
settings-shortcut-choose-question-option-1 = Choose question option 1
settings-shortcut-choose-question-option-2 = Choose question option 2
settings-shortcut-choose-question-option-3 = Choose question option 3
settings-shortcut-choose-question-option-4 = Choose question option 4
settings-shortcut-choose-question-option-5 = Choose question option 5
settings-shortcut-choose-question-option-6 = Choose question option 6
settings-shortcut-choose-question-option-7 = Choose question option 7
settings-shortcut-choose-question-option-8 = Choose question option 8
settings-shortcut-choose-question-option-9 = Choose question option 9
settings-shortcut-application-vim-count-0 = Application Vim count 0
settings-shortcut-application-vim-count-1 = Application Vim count 1
settings-shortcut-application-vim-count-2 = Application Vim count 2
settings-shortcut-application-vim-count-3 = Application Vim count 3
settings-shortcut-application-vim-count-4 = Application Vim count 4
settings-shortcut-application-vim-count-5 = Application Vim count 5
settings-shortcut-application-vim-count-6 = Application Vim count 6
settings-shortcut-application-vim-count-7 = Application Vim count 7
settings-shortcut-application-vim-count-8 = Application Vim count 8
settings-shortcut-application-vim-count-9 = Application Vim count 9
settings-shortcut-count-digit-0 = Count digit 0
settings-shortcut-count-digit-1 = Count digit 1
settings-shortcut-count-digit-2 = Count digit 2
settings-shortcut-count-digit-3 = Count digit 3
settings-shortcut-count-digit-4 = Count digit 4
settings-shortcut-count-digit-5 = Count digit 5
settings-shortcut-count-digit-6 = Count digit 6
settings-shortcut-count-digit-7 = Count digit 7
settings-shortcut-count-digit-8 = Count digit 8
settings-shortcut-count-digit-9 = Count digit 9
settings-shortcut-category-application = Application
settings-shortcut-category-chat = Chat
settings-shortcut-category-transcript = Transcript
settings-shortcut-category-menus = Menus
settings-shortcut-category-text-editing = Text Editing
settings-shortcut-category-composer-vim = Composer Vim
settings-shortcut-category-application-vim = Application Vim

# Semantic runtime state presentation
settings-update-disabled = Automatic updates are unavailable in this build.
settings-update-idle = Not checked yet
settings-update-checking = Checking for updates…
settings-update-current = Up to date
settings-update-available = Update available
settings-update-downloading = Downloading update…
settings-update-ready = Ready to update
settings-update-installing = Installing update…
settings-update-restart-required = Restart required
# $status is a translated update status; $version is a version number.
settings-update-version-status = { $status } · v{ $version }
settings-update-download = Download update
settings-update-restart = Restart to Update
settings-update-relaunch = Restart Maple
settings-account-anonymous = Anonymous
settings-permission-accessibility = Accessibility
settings-permission-screen-recording = Screen Recording
settings-permission-desktop-helper = GNOME helper extension
# $permission is a translated permission name.
settings-permission-granted = { $permission }: on
# $permission is a translated permission name.
settings-permission-needed = { $permission }: needed
settings-integration-cua-name = Computer use
settings-integration-cua-description = Let Maple see your screen and use apps on this computer for you: clicking, typing and scrolling.
settings-integration-codex-description = Let a task hand work to the Codex CLI installed on this computer, with its own account.
settings-integration-claude-description = Let a task hand work to the Claude Code CLI installed on this computer, with its own account.
settings-integration-maple-description = Let a task hand work to another Maple model with its own context. Nothing to install or sign in to.
# The status badge of an integration that comes with Maple, so there is nothing to install or detect.
settings-integration-built-in = Built in
# $date is a formatted date.
settings-billing-renews = Renews { $date }
# $date is a formatted date.
settings-billing-expires = Expires { $date }
settings-billing-month = month
settings-billing-year = year
settings-billing-week = week
settings-billing-day = day
# $amount is a formatted price; $period is a translated billing period.
settings-billing-price-period = { $amount }/{ $period }
settings-navigation-no-region = There is no Settings region in that direction
settings-navigation-unavailable = That application Vim command is not available on this Settings target
settings-navigation-count-limit = Application Vim count capped at 999999
settings-month-january = January
settings-month-february = February
settings-month-march = March
settings-month-april = April
settings-month-may = May
settings-month-june = June
settings-month-july = July
settings-month-august = August
settings-month-september = September
settings-month-october = October
settings-month-november = November
settings-month-december = December
# $month is a translated month name; $day and $year are numbers.
settings-date = { $month } { $day }, { $year }
settings-usage-scope = Your whole account: Maple Chat and Maple Work on every device, plus requests made with your API keys. Not just this computer.
settings-usage-loading = Loading usage…
settings-usage-retry = Try again
# $left is a formatted number of credits.
settings-usage-left = { $left } left
# $used and $allowance are formatted numbers of credits.
settings-usage-plan-amount = { $used } of { $allowance } plan credits used
# $used and $allowance are formatted numbers of credits.
settings-usage-team-amount = { $used } of { $allowance } team credits used
# $credits is a formatted number.
settings-usage-team-you = You { $credits }
# $credits is a formatted number.
settings-usage-team-rest = Rest of team { $credits }
settings-usage-team-footer = Everything below is your own usage. The pool above includes the whole team.
# $reset is a short date such as Dec 1.
settings-usage-pace-exhausted = Plan credits ran out. Add Extra credits to keep going before the reset on { $reset }.
# $reset is a short date such as Dec 1.
settings-usage-pace-exhausted-extra = Plan credits ran out. Extra credits cover usage while your balance lasts. Plan credits reset on { $reset }.
# $reset is a short date such as Dec 1.
settings-usage-pace-team-exhausted = The team pool ran out. Add Extra credits to your own account to keep going before the reset on { $reset }.
# $reset is a short date such as Dec 1.
settings-usage-pace-team-exhausted-extra = The team pool ran out. Your own Extra credits cover your usage while your balance lasts. The pool resets on { $reset }.
# $pace is a formatted number of credits and $count the same number for plurals; $allowance is a formatted number such as 20,000; $date is a short date.
settings-usage-pace-runs-out = About { $pace } { $count ->
    [one] credit
   *[other] credits
} a day reaches { $allowance } around { $date }. After that, you need Extra credits until the reset.
# $pace is a formatted number of credits and $count the same number for plurals; $allowance is a formatted number such as 20,000; $date is a short date.
settings-usage-pace-runs-out-extra = About { $pace } { $count ->
    [one] credit
   *[other] credits
} a day reaches { $allowance } around { $date }. After that, Extra credits cover the rest.
# $pace is a formatted number of credits and $count the same number for plurals; $allowance is a formatted number such as 20,000; $date is a short date.
settings-usage-pace-team-runs-out = About { $pace } { $count ->
    [one] credit
   *[other] credits
} a day reaches { $allowance } around { $date }. After that, you need your own Extra credits until the reset.
# $pace is a formatted number of credits and $count the same number for plurals; $allowance is a formatted number such as 20,000; $date is a short date.
settings-usage-pace-team-runs-out-extra = About { $pace } { $count ->
    [one] credit
   *[other] credits
} a day reaches { $allowance } around { $date }. After that, your own Extra credits cover your usage.
# $pace is a formatted number of credits and $count the same number for plurals; $projected and $allowance are formatted numbers such as 18,000; $reset is a short date.
settings-usage-pace-on-track = About { $pace } { $count ->
    [one] credit
   *[other] credits
} a day comes to roughly { $projected } of { $allowance } by { $reset }.
settings-usage-history-title = Usage history
settings-usage-range-picker = Usage range
settings-usage-range-last-30-days = Last 30 days
settings-usage-range-this-month = This month
# $dates is a span of dates such as Nov 1 – Nov 8.
settings-usage-range-this-month-dates = This month · { $dates }
settings-usage-range-previous = Previous months
# $dates is a span of dates such as Nov 1 – Nov 8.
settings-usage-range-month-to-date = { $dates }, month to date
settings-usage-range-error = Couldn't load usage for this range.
settings-usage-tile-credits = Credits used
settings-usage-tile-requests = Requests
settings-usage-tile-active = Active days
# $active and $days are numbers: days with usage, and days in the range.
settings-usage-tile-active-value = { $active } of { $days }
settings-usage-show = Show
settings-usage-split-by = Split by
settings-usage-metric-credits = Credits
settings-usage-metric-requests = Requests
settings-usage-metric-tokens = Tokens
settings-usage-split-model = Model
settings-usage-split-app = App
settings-usage-split-pool = Plan / Extra
settings-usage-split-token = Token type
settings-usage-split-word-model = model
settings-usage-split-word-app = app
settings-usage-split-word-pool = which balance paid
settings-usage-split-word-token = input, cached input and output
settings-usage-daily-title-credits = Daily credits
settings-usage-daily-title-requests = Daily requests
settings-usage-daily-title-tokens = Daily tokens
# $title is the chart's heading, such as Daily credits; $split is how bars are split, such as model.
settings-usage-daily-label = { $title }, split by { $split }
settings-usage-marker-reset = Plan credits reset
settings-usage-extra-span = Plan credits ran out · Extra credits used
settings-usage-no-usage = No usage in this range.
settings-usage-apps-title = By app
settings-usage-apps-description = Credits by the app that sent each request.
# $percent is a percentage such as 12%.
settings-usage-apps-api-share = { $percent } through API keys, in any app
settings-usage-models-title = By model
settings-usage-models-description = Every model that ran for your account in this range, including background requests Maple makes for you.
settings-usage-col-model = Model
settings-usage-col-requests = Requests
settings-usage-col-input = Input
settings-usage-col-cached = Cached input
settings-usage-col-output = Output
settings-usage-col-credits = Credits
settings-usage-col-share = Share
settings-usage-col-time = Time
settings-usage-col-source = Source
settings-usage-col-app = App
# $count is a number of further apps.
settings-usage-origin-more = { $count } more
# $percent is a percentage such as 62%; $origin is an app such as Chat.
settings-usage-origin-share = { $percent } { $origin }
settings-usage-origin-chat = Chat
settings-usage-origin-work = Work
settings-usage-origin-proxy = Proxy
settings-usage-origin-api = API keys
settings-usage-token-input = Input
settings-usage-token-cached = Cached input
settings-usage-token-output = Output
settings-usage-more-models = More models
settings-usage-pool-plan = Plan credits
settings-usage-pool-extra = Extra credits
settings-usage-months-title = Last 12 months
settings-usage-months-description = Credits per calendar month by app. The current month is shown so far.
settings-usage-months-label = Credits per calendar month by app
settings-usage-requests-title = Recent requests
settings-usage-requests-description = Every request your account made, newest first.
settings-usage-requests-loading = Loading requests…
settings-usage-requests-error = Couldn't load recent requests.
settings-usage-requests-empty = No requests yet.
settings-usage-requests-more-error = Couldn't load more requests.
settings-usage-load-more = Load more
settings-usage-source-api-key = API key
# $app is an app name: Chat, Work or Proxy.
settings-usage-source-with-key = { $app } · API key
settings-usage-paid-extra = Extra
settings-usage-prices-title = Current model prices
settings-usage-prices-description = Credits per 1 million tokens, as charged today. 1,000 credits is $1 at list price.
settings-usage-prices-loading = Loading prices…
settings-usage-prices-error = Couldn't load prices.
settings-usage-price-same-as-input = Same as input
settings-usage-prices-note = Usage above shows the credits actually charged at the time, so older requests may not match today's prices.
settings-usage-prices-unlisted = Models marked — no longer have a listed price.
settings-usage-prices-vary = * Depends on the provider that served the request; the default is shown.
settings-usage-about-title = About these numbers
settings-usage-about-account-title = Your whole account
settings-usage-about-account = Maple Chat, Maple Work and Maple Proxy on every device, plus your API keys.
settings-usage-about-apps-title = Apps and API keys
settings-usage-about-apps = Each request counts toward the app that sent it, even when it used an API key, including the Local Proxy in Chat and the Local API in Work. API keys on their own are requests that named no app, such as direct API calls. Requests from before apps reported their name count as Chat unless they used an API key.
settings-usage-about-credits-title = Credits
# $plan is a product name such as Pro, not translated; $allowance is a formatted number.
settings-usage-about-credits-plan = Credits measure usage at our API list prices: 1,000 credits is $1 of usage. Your { $plan } plan includes { $allowance } credits each billing period. Extra credits are used only after plan credits run out. They don't expire and require an active subscription to use.
# $allowance is a formatted number.
settings-usage-about-credits-unnamed = Credits measure usage at our API list prices: 1,000 credits is $1 of usage. Your plan includes { $allowance } credits each billing period. Extra credits are used only after plan credits run out. They don't expire and require an active subscription to use.
# $allowance is a formatted number.
settings-usage-about-credits-team = Credits measure usage at our API list prices: 1,000 credits is $1 of usage. Your team shares { $allowance } credits each billing period. Extra credits on your own account are used only after the team's credits run out. They don't expire and require an active subscription to use.
settings-usage-about-background-title = Background requests
settings-usage-about-background = Maple also sends requests for you, for example to name chats, summarize tool results, choose a model for Auto, or shorten long conversations. They run on whichever model Maple uses for that job, which can change, and they count toward your usage. They are listed under that model.
settings-usage-about-auto-title = Auto, Quick and Powerful
settings-usage-about-auto = These choose a model for each request. Usage is listed under the model that actually ran.
settings-usage-about-tokens-title = Input, cached input and output
settings-usage-about-tokens = Input is new prompt text. Cached input is prompt text the model reused from a recent request; models that support it charge less for it, and some models don't report it (shown as —). Output is what the model wrote. The three add up to your total tokens.
settings-usage-about-prices-title = Prices
settings-usage-about-prices = The price table shows today's prices. Usage shows the credits actually charged at the time.
settings-usage-about-free-title = Not counted
settings-usage-about-free = Voice input, read aloud and web search don't use credits.
settings-usage-about-zone-title = Time zone
# $zone is a time zone name such as America/Chicago.
settings-usage-about-zone = Days are shown in your time zone ({ $zone }).
# $month is a short month name such as Oct; $day is a number.
settings-usage-short-date = { $month } { $day }
# $weekday is a short weekday name such as Wed; $date is a short date such as Oct 14.
settings-usage-weekday-date = { $weekday }, { $date }
# $month is a month name such as October; $year is a number.
settings-usage-month-year = { $month } { $year }
settings-usage-month-jan = Jan
settings-usage-month-feb = Feb
settings-usage-month-mar = Mar
settings-usage-month-apr = Apr
settings-usage-month-may = May
settings-usage-month-jun = Jun
settings-usage-month-jul = Jul
settings-usage-month-aug = Aug
settings-usage-month-sep = Sep
settings-usage-month-oct = Oct
settings-usage-month-nov = Nov
settings-usage-month-dec = Dec
settings-usage-weekday-mon = Mon
settings-usage-weekday-tue = Tue
settings-usage-weekday-wed = Wed
settings-usage-weekday-thu = Thu
settings-usage-weekday-fri = Fri
settings-usage-weekday-sat = Sat
settings-usage-weekday-sun = Sun
# $time is a clock time such as 2:41 PM.
settings-usage-time-today = Today { $time }
# $time is a clock time such as 2:41 PM.
settings-usage-time-yesterday = Yesterday { $time }
# $date is a date such as Oct 20; $time is a clock time such as 3:05 PM.
settings-usage-time-date = { $date }, { $time }
# $value is a formatted number and $count the same number for plurals.
settings-usage-tip-credits = { $value } { $count ->
    [one] credit
   *[other] credits
}
# $value is a short number such as 1.2M and $count the number for plurals.
settings-usage-tip-tokens = { $value } { $count ->
    [one] token
   *[other] tokens
}
# $models lists model names with short amounts, separated by dots.
settings-usage-tip-more-models = More models: { $models }
# $requests is a formatted number and $count the same number for plurals.
settings-usage-tip-requests = { $count ->
    [one] { $requests } request
   *[other] { $requests } requests
}
# $credits is a formatted number.
settings-usage-tip-extra = { $credits } from Extra credits
# $label is a month and year such as November 2026.
settings-usage-tip-so-far = { $label } (so far)
# $name is a product name such as Pro, not translated.
settings-plan-name = { $name } Plan
settings-reset-monthly = Monthly
settings-reset-soon = in less than 1 hour
settings-reset-tomorrow = Tomorrow
# $count is a number of hours.
settings-reset-hours = { $count ->
    [one] in { $count } hour
   *[other] in { $count } hours
    }
# $count is a number of days.
settings-reset-days = { $count ->
    [one] in { $count } day
   *[other] in { $count } days
    }
settings-remote-blocked-password-protected = Its data is password protected. Update it there.
settings-remote-blocked-unsupported-installation = This installation updates only on that computer.
settings-remote-blocked-updates-disabled = Updates are off for this build.
settings-remote-blocked-update-not-ready = The update isn’t ready there yet.
settings-remote-blocked-busy = It’s busy. Try again shortly.
settings-remote-blocked-desktop-unavailable = Open Maple on that computer to update it.
settings-remote-blocked-coordinator-unavailable = Update it on that computer.
settings-remote-blocked-pairing-confirmation-required = Pair it again to update it remotely.
settings-remote-blocked-unknown = It can’t be updated remotely.
settings-remote-refused-authorization-changed = Not updated. The pairing changed. Check again, or pair it again.
settings-remote-refused-update-changed = Not updated. The update changed. Check again.
settings-remote-refused-not-ready = Not updated. It wasn’t ready. Check again.
settings-remote-refused-unsupported = Not updated. This version can’t update remotely. Update it there.
settings-remote-refused-account-changed = Not updated. The account changed. Reopen Settings.
settings-remote-refused-busy = Not updated. It was busy. Check again shortly.
settings-remote-refused-unavailable = Not updated. It didn’t accept the request. Check again.
settings-remote-refused-download-required = Not updated. It must download the update first. Turn on automatic downloads there, or update it there.
settings-permission-guidance-accessibility = Accessibility: Grant Maple this access in System Settings, then fully quit and reopen Maple.
settings-permission-guidance-screen-recording = Screen Recording: Grant Maple this access in System Settings, then fully quit and reopen Maple.
settings-credits-whole-dollars = Enter a whole-dollar amount
# $amount is a whole dollar amount.
settings-credits-minimum = The minimum is ${ $amount }
# $amount is a whole dollar amount.
settings-credits-maximum = The maximum is ${ $amount }
# $count is a number of minutes.
settings-password-progress-estimate = { $count ->
    [one] About { $count } minute left.
   *[other] About { $count } minutes left.
    }
# $done and $total are formatted sizes such as 2.1 GB.
settings-password-progress-bytes = Copied about { $done } of { $total }.
settings-password-progress-committing = Finishing the change. Keep Maple open.
# $message is the sentence shown first, which may be untranslated.
settings-password-unconfirmed-attempt = { $message } Keep this passphrase. Maple could not confirm the previous attempt. Reopen Maple to check the store before trying again.

# Shared clipboard controls used by Settings
common-copy = Copy
common-copied = Copied

# Settings layouts merged from master
settings-section-api = API
settings-api-intro = Connect AI apps and tools to Maple with an OpenAI-compatible API.
settings-api-learn-more = Learn more about the API
settings-api-key-per-app-help = Give each app its own key. You can copy a key only once, when you create it.
settings-api-delete-key = Delete key
settings-local-api-connect-help = Add the base URL and an API key to your AI app's provider settings. Requests use Maple's secure backend and your API credits.
settings-local-api-routes-help = Serves /v1/models, /v1/chat/completions, /v1/embeddings, and /v1/systemone. Browser requests are blocked.
settings-local-api-lifecycle-help = Stays on while Maple is running and unlocked, even with the window closed. Signing out, locking, or quitting stops it.
settings-local-api-base-url = Base URL
settings-local-api-port-address = Always on 127.0.0.1.
settings-local-api-stop-to-edit = Turn the API off to change its port.
settings-local-api-save-resume = Save and resume
settings-local-api-save-retry = Save and retry
settings-local-api-off-help = Let AI apps on this computer connect with an API key, even while you use a remote agent.
settings-local-api-off = Off
settings-local-api-running = Running
settings-local-api-ready-help = Ready for requests from apps on this computer.
settings-local-api-resume-help = Select Resume to accept requests on this computer.
settings-local-api-failed-help = Check the port, then try again.
settings-advanced-no-attention = Your local Maple data doesn't need attention.
# $name is an API key name typed by the user.
settings-api-delete-key-name = Delete key { $name }
settings-local-api-checking = Checking…
settings-local-api-unavailable = Unavailable

## Flows: sign-in, plan and local store gates

flows-login-empty-credentials = Enter your email and password
flows-login-empty-guest-credentials = Enter your account ID and password
flows-login-paste-required = Paste the URL you were redirected to
flows-login-email = Email
flows-login-account-id = Account ID
flows-login-password = Password
flows-login-callback = Paste the URL you were redirected to…
flows-login-anonymous = Sign in to an anonymous account
flows-login-back = Back to email sign in
flows-login-or = or continue with
flows-login-anon = Anon
flows-login-paste-instructions = Your browser opened the sign-in page. After you approve, the site redirects you; paste that final URL here.
flows-login-hosted-instructions = Continue in your browser. Maple will sign in automatically when you finish.
flows-login-waiting = Waiting for your browser…
flows-login-signing-in = Signing in…
flows-login-sign-in = Sign in
# $url is the unchanged sign-in service URL.
flows-login-destination = Sign in to { $url }
# $provider is an unchanged provider brand (GitHub, Google, Apple).
flows-login-provider = Finish signing in with { $provider }
flows-plan-title = Maple Work isn't available on the Free plan
flows-plan-body = Free use isn't available at this time. Upgrade your plan on the Maple website, then check again.
flows-plan-guest-body = On the website, choose Log in as Anonymous and enter this Account ID and your password. Anonymous accounts pay with Bitcoin.
flows-plan-still-free = Your account is still on the Free plan.
flows-plan-check-failed = Couldn't check your plan. Try again.
flows-plan-opened = Opened the pricing page in your browser.
flows-plan-signing-out = Signing out…
flows-plan-sign-out = Sign out
flows-plan-checking = Checking…
flows-plan-check = Check again
flows-plan-upgrade = Upgrade on the website
flows-store-unlock-password = Unlock password
flows-store-type-start-fresh = Type START FRESH
flows-store-type-erase = Type ERASE
flows-store-cancelling = Cancelling before the store is replaced…
flows-store-committing = The store is committing. Wait for it to finish.
flows-store-enter-password = Enter your unlock password to continue.
# $confirmation is the exact machine token ERASE or START FRESH; never translate it.
flows-store-confirm-required = Type { $confirmation } exactly to continue.
flows-store-locked = Maple is locked.
flows-store-locked-body = Enter your unlock password to open your tasks.
flows-store-setup = Start fresh on this computer
flows-store-setup-body = Choose a password for this version's new store, or continue without a password.
flows-store-damaged = Maple's local store needs attention.
flows-store-damaged-body = You can permanently delete this computer's current Maple local data and create a new store.
flows-store-maintenance = Updating your local store…
flows-store-maintenance-body = Wait for the local store operation to finish.
flows-store-opening = Opening Maple…
flows-store-ready = Your local store is ready.
flows-store-erase = Erase this version's local data
flows-store-cancel = Cancel
flows-store-unlocking = Unlocking…
flows-store-unlock = Unlock
flows-store-forgot = Forgot password?
flows-store-set-password = Set an unlock password
flows-store-no-password = Continue without a password
flows-store-verify-body = If this store uses a password, enter its current unlock password to verify and repair its generation metadata.
flows-store-verifying = Verifying…
flows-store-verify = Verify and unlock
flows-store-start-fresh-body = Type START FRESH to permanently delete this computer's current Maple local data and create a new store.
flows-store-start-fresh = Delete current data and start fresh
flows-store-erase-menu = Erase local data…
flows-store-compatible = Use a compatible Maple version
flows-store-private-path = Choose a private local data location
flows-store-operation-version = This local operation needs a compatible Maple version
flows-store-unavailable = Maple could not open local data
# $phase is a translated host phase; unknown future phase codes remain unchanged.
flows-store-repair-progress = Local repair: { $phase }. Wait for its verified result.
flows-store-refusal-newer = This local store requires a newer Maple version. Update Maple and reopen this store.
flows-store-refusal-schema = This Maple version cannot open this local store schema. Use a compatible Maple build and keep the store folder intact.
flows-store-refusal-filesystem = This local store needs a local disk. Close Maple, keep the original folder, and copy this store to a private local folder before restarting with that data location.
flows-store-refusal-unsafe-path = This local store is not in a private, safe folder. Close Maple and use a private local copy with the correct ownership and permissions.
flows-store-refusal-operation = This Maple version cannot resume this local store operation. Keep the store folder intact and reopen it with a compatible Maple build.
flows-store-refusal-unavailable = Maple could not open this local store. Check disk space and access permissions, then restart Maple.
flows-repair-cancelling = Cancelling recovery before replacement…
flows-repair-cannot-cancel = Recovery can no longer be cancelled. Wait for its result.
flows-repair-confirm-required = Type SAVE READABLE DATA exactly after reviewing the preview.
flows-repair-password = Current unlock password
flows-repair-confirmation = Type the confirmation exactly
flows-repair-intro = Inspect this computer's current local store. Previous app data is left untouched.
flows-repair-unavailable = Diagnostics for an encrypted store are unavailable in this build.
flows-repair-authenticate-body = Enter the current unlock password to inspect this encrypted store.
flows-repair-authenticate = Authenticate for diagnostics
flows-repair-check = Check integrity
flows-repair-copy = Copy a diagnostic report
flows-repair-preview-body = Experimental recovery can save some readable data. Previewing is limited to five minutes and may stop without a result. A failed or cancelled preview leaves the original unchanged.
flows-repair-preview = Preview experimental recovery
flows-repair-next = Review next dropped rows
flows-repair-save-body = Saving readable data permanently deletes the original damaged store after its verified replacement is installed. The listed unreadable data will be lost. Type SAVE READABLE DATA to confirm.
flows-repair-save = Save readable data and replace original
flows-repair-cancel = Cancel
# $tasks, $rows, $droppedTasks and $droppedRows are counts from the recovery preview; $rebuild counts retained tasks whose timelines need rebuilding.
flows-repair-preview-counts = { $tasks } tasks and { $rows } readable source rows can be kept. { $droppedTasks } tasks and { $droppedRows } rows will be dropped. { $rebuild } retained tasks need their timelines rebuilt.
# $phase is the translated recovery phase.
flows-repair-progress = Local recovery: { $phase }.
# $phase is the recovery phase; $completed and $total count bytes.
flows-repair-progress-bytes = Local recovery: { $phase }. { $completed } of { $total } bytes.
# $status is a redacted status; $complete is a translated yes or no; $findings is a count. Never task content.
flows-repair-diagnostic = Integrity check: { $status }. Complete: { $complete }. Findings: { $findings }. The diagnostic report contains no task content.
flows-repair-yes = yes
flows-repair-no = no
flows-repair-phase-idle = idle
flows-repair-phase-preparing = preparing
flows-repair-phase-exporting = exporting
flows-repair-phase-verifying = verifying
flows-repair-phase-committing = committing
flows-repair-phase-complete = complete
flows-repair-phase-checking = checking
flows-repair-phase-previewing = previewing
flows-repair-phase-authenticating = authenticating
flows-repair-status-clean = clean
flows-repair-status-partial = partial
flows-repair-status-damaged = damaged
flows-repair-status-unknown = unknown
flows-login-completing = Completing…
flows-login-complete = Complete sign in
flows-oauth-signed-in = Signed in
flows-oauth-close = You can close this tab.
flows-oauth-signed-in-maple = Signed in to Maple Work
flows-oauth-not-saved = Your session could not be saved. You will need to sign in again when you restart the app. You can close this tab.
flows-oauth-failed = Sign-in could not finish
flows-oauth-retry = Return to Maple Work and start again. You can close this tab.
flows-login-task-cancelled = The task was cancelled

## Native desktop, menus, and shared controls

native-edit = Edit
native-undo = Undo
native-redo = Redo
native-cut = Cut
native-copy = Copy
native-paste = Paste
native-select-all = Select All
native-task = Task
native-new-task = New Task
native-search-tasks = Search Tasks
native-next-task = Next Task
native-previous-task = Previous Task
native-choose-project = Choose Project…
native-view = View
native-toggle-sidebar = Toggle Sidebar
native-show-archived = Show Archived Tasks
native-help = Help
native-show-diagnostic-log = Show Diagnostic Log
native-check-updates = Check for Updates…
native-settings = Settings…
native-services = Services
native-hide-others = Hide Others
native-show-all = Show All
# $app is the application display name.
native-about = About { $app }
# $app is the application display name.
native-hide = Hide { $app }
# $app is the application display name.
native-quit = Quit { $app }
native-open-maple = Open Maple
native-quit-maple = Quit Maple
native-remote-on = Maple — remote access on
native-remote-off = Maple — remote access off
native-store-resident = Maple — local data unlocked or changing
native-add-dictionary = Add to dictionary
native-this-computer = This Computer
native-minimize = Minimize
native-maximize = Maximize or restore
native-close = Close
native-key-control = Ctrl
native-key-alt = Alt
native-key-shift = Shift
native-key-platform = Win
native-key-escape = Esc
native-key-space = Space
native-key-pageup = PgUp
native-key-pagedown = PgDn
native-key-home = Home
native-key-end = End
native-save-failed = Maple couldn't save local data
native-store-attention = Local data needs attention
native-retry-saving = Retry saving
native-keep-viewing = Keep viewing
native-ok = OK
native-installed = Update installed
native-restart = Restart Maple
native-keep-open = Keep open
native-retry-quit = Retry Quit
native-stop-title = Still working…
native-still-open = Still open.
# The UnknownActivity prompt's headline: the host could not be asked what is
# live, so the title must not claim any work is running.
native-quit-unknown-title = Quit Maple?
native-unknown-activity = The host could not report its activity. Quitting will attempt to stop any attached editors, tasks and remote connections, and wait for the host to release local data.
native-keep-open-title = Keep Maple open?
native-no-tray = This desktop has no available tray to reopen Maple. Keep this window open while Maple holds local data unlocked, or Quit Maple to stop its host.
native-signing-in = Signing in…
native-stop-existing-title = Stop the existing Maple host?
native-stop-existing-detail = This stops running tasks and remote access for this profile. Maple will reopen with this build.
native-cancel = Cancel
native-stop-reopen = Stop and reopen
native-startup-title = Maple could not start
native-startup-details = Details
native-startup-log-file = Log file
native-startup-copy-details = Copy details
native-startup-details-copied = Copied
native-startup-show-log = Show log file
native-diagnostic-log-missing-title = Diagnostic log not found
# $path is the home-relative log file path.
native-diagnostic-log-missing-body = No diagnostic log file exists yet at { $path }.
native-stopping = Stopping…
native-stop-existing = Stop existing host and reopen
native-wait-stop = Keep Maple open until its host has finished stopping. Local data may remain unlocked while it is still running.
native-stopping-host = Stopping host…
native-retry-stop = Retry stopping host
native-quit-not-stopped = Maple has not finished stopping. Local data may remain unlocked and tasks may still be active. Keep Maple open or retry Quit.
native-close-save-failed = Maple could not save settings before closing. Keep Maple open and retry.
native-close-state-failed = Maple could not check its local data state. Keep this window open and retry.
native-stop-complete = The Maple host has stopped. You can close Maple and try starting it again.
native-stop-unavailable = Maple cannot retry stopping its host. Keep this process open until the host has been stopped.
# $error is an external diagnostic, preserved verbatim.
native-stop-failed = Maple could not finish stopping its host: { $error }. Keep this window open and retry stopping the host before relaunching Maple.
# $error is an external diagnostic, preserved verbatim.
native-restart-failed = Could not restart Maple: { $error }
# $count running tasks for the Quit prompt.
native-quit-item-tasks = { $count } running { $count ->
    [one] task
   *[other] tasks
}
# $count attached editors for the Quit prompt.
native-quit-item-editors = { $count } attached { $count ->
    [one] editor
   *[other] editors
}
# $count remote controllers for the Quit prompt.
native-quit-item-controllers = { $count } remote { $count ->
    [one] controller
   *[other] controllers
}
# $count background jobs for the Quit prompt.
native-quit-item-jobs = { $count } background { $count ->
    [one] job
   *[other] jobs
}
# $count API requests for the Quit prompt.
native-quit-item-requests = { $count } API { $count ->
    [one] request
   *[other] requests
}
# The Quit prompt's body: $count is how many kinds of work are live (at most
# five), $a, $b, $c, $d and $e are those items, and $api is
# ", including the local API," or empty when the local API is not running.
native-quit-activity = { $count ->
    [1] { $a }. Quitting stops the host{ $api } and then closes.
    [2] { $a } and { $b }. Quitting stops the host{ $api } and then closes.
    [3] { $a }, { $b }, and { $c }. Quitting stops the host{ $api } and then closes.
    [4] { $a }, { $b }, { $c }, and { $d }. Quitting stops the host{ $api } and then closes.
    [5] { $a }, { $b }, { $c }, { $d }, and { $e }. Quitting stops the host{ $api } and then closes.
   *[0] Quitting stops the host{ $api } and then closes.
}
# The $api clause of native-quit-activity.
native-quit-api-clause = , including the local API,
# $version is the app version; $status is the localized updater status.
native-about-details = Version { $version }
    { $status }
native-disk-full-unopened = The disk is full and Maple could not open its local store. Free disk space, quit and reopen Maple, then unlock again if prompted.
native-disk-full-open = The disk is full. Recent changes could not be saved. Keep Maple open, free disk space, then retry saving.
native-save-failed-open = Recent changes could not be saved. Keep Maple open and retry saving before quitting.
native-remote-update-required = Update required — select to retry after updating

## Flows: retained store-mode notices
# $date preserves the recorded UTC date and time (YYYY-MM-DD HH:MM UTC).
flows-mode-notice-set = An unlock password was set on this computer at { $date }.
# $date preserves the recorded UTC date and time (YYYY-MM-DD HH:MM UTC).
flows-mode-notice-changed = Your unlock password was changed on this computer at { $date }.
# $date preserves the recorded UTC date and time (YYYY-MM-DD HH:MM UTC).
flows-mode-notice-rotated = Your unlock password was changed and your local data was re-encrypted on this computer at { $date }.
# $date preserves the recorded UTC date and time (YYYY-MM-DD HH:MM UTC).
flows-mode-notice-removed = Your unlock password was removed on this computer at { $date }.

## Chat surface

chat-thinking-title = Thinking
chat-thinking-unsupported = This model does not support thinking
chat-thinking-loading = Loading thinking options…
chat-thinking-saving = Saving thinking level…
chat-thinking-unavailable = Thinking options unavailable
chat-thinking-choose-model = Choose a model first
chat-thinking-retry = Retry
chat-thinking-off = Off
chat-thinking-minimal = Minimal
chat-thinking-low = Low
chat-thinking-medium = Medium
chat-thinking-high = High
chat-thinking-xhigh = Extra high
chat-effort = Effort
chat-effort-reset = Reset to recommended
chat-effort-faster = Faster
chat-effort-deeper = Deeper
# $model is the model's name; $effort is its effort level, such as High.
chat-model-effort-chip = { $model }, { $effort } effort
chat-feedback-placeholder = What would you like us to know?
chat-feedback-send = Send feedback
chat-feedback-sending = Sending your feedback…
chat-feedback-cancel-label = Cancel feedback
chat-feedback-cancel = Cancel
chat-feedback-busy = Sending…
chat-feedback-privacy = Sent anonymously with app version, platform and build profile. No account or chat history is attached. Please avoid sharing sensitive information.
chat-feedback-bug = Bug
chat-feedback-idea = Idea
chat-feedback-other = Other
# $length is the number of characters typed.
chat-feedback-length = { $length } / 5,000 · Shift+Enter for a new line
chat-thinking-max = Maximum
chat-wait-new-task = Wait for the new task to be created, then switch projects
chat-absolute-path = Enter an absolute directory path
chat-invalid-unicode-path = This folder path is not valid Unicode
chat-wait-project = Wait for the project selection to finish, then try again
chat-choose-project = Choose a project before creating a task
chat-compacting = Compacting…
chat-compacted = Conversation compacted
chat-file-busy = Wait for the other file to finish opening
# $name is the name of the file being downloaded.
chat-file-downloading = Downloading { $name }…
# $name is the file's name as saved in the Downloads folder.
chat-file-saved = Saved { $name } to Downloads
chat-file-damaged = The file did not arrive intact. Try again.
chat-file-not-saved = The file could not be saved to Downloads.
chat-thinking-still-saving = The thinking level is still being saved
chat-runtime-starting = Agent runtime is still starting
chat-task-creating = The task is still being created
chat-btw-question = Type /btw followed by a question
chat-answer-first = Answer the question above first
chat-files-preparing = Files are still being prepared; try again in a moment
chat-no-task = No task selected
chat-skill-loading = Loading skill…
chat-skill-removed = That skill is no longer installed
chat-host-received = The host received your message. Nothing was resent.
chat-no-longer-waiting = The task was no longer waiting for that answer
chat-wait-answer = Wait for the current answer first
chat-feedback-thanks = Thanks for your feedback!
chat-no-speech = No speech was recognized
chat-nothing-to-read = There is nothing to read aloud
chat-toggle-sidebar = Toggle sidebar
chat-search = Search
chat-new-task = New task
chat-integrations = Integrations
chat-mode = Permissions
chat-mode-read-only = Read only
chat-mode-read-only-note = Reads and builds run. Maple asks before anything else.
chat-mode-auto = Auto
chat-mode-auto-note = Most work runs. Maple asks before anything risky.
chat-mode-full-access = Full access
chat-mode-full-access-note = Everything runs without asking.
chat-mode-read-only-chip = Permissions: Read only
chat-mode-auto-chip = Permissions: Auto
chat-mode-full-access-chip = Permissions: Full access
# The mode chip's accessible name while a change to the mode is being saved.
# $mode is the mode picked, such as Read only.
chat-mode-changing-chip = Permissions: changing to { $mode }…
# The mode chip's tooltip and accessible description while a change is being saved.
# $mode is the mode the task keeps until then, such as Auto.
chat-mode-changing-note = { $mode } still applies until the change is saved.
# The mode chip's tooltip and accessible description while an earlier change is
# still being saved before the one picked: the task may run in that one meanwhile.
# $mode is the mode of the earlier change, such as Full access.
chat-mode-changing-between-note = { $mode } may apply until the change is saved.
chat-attach = Attach files or images
chat-stop-recording = Stop recording
chat-dictate = Dictate
chat-projects = Projects
chat-choose-folder-menu = Use existing folder…
chat-recent-projects = Recent projects
chat-scratch-switched-computers = Message not sent: you switched computers. Send again to continue.
chat-no-integrations = No integrations available for this task.
chat-integrations-loading = Loading integrations…
chat-integrations-unavailable = Could not list integrations. Open Integrations again to retry.
chat-setup-integrations = Set up in Settings → Integrations
chat-manage-integrations = Manage integrations…
chat-side-thread-hint = Side thread; messages stay here until Esc
chat-thinking = Thinking…
chat-subagents = Subagents
chat-plan = Plan
chat-starting = Starting Maple…
chat-opening-task = Opening task…
chat-creating-task = Creating the task…
chat-sending = Sending…
chat-cancel = Cancel
chat-shrink-composer = Shrink composer
chat-expand-composer = Expand composer
chat-stop-run = Stop the run
chat-queue-next-turn = Queue for next turn
chat-steer-current-run = Steer into current run
chat-send = Send
chat-model = Model
# The model panel's sections and the badge on a popular model.
chat-model-group-capable = Most capable
chat-model-group-uncensored = Uncensored
chat-model-group-fast = Fast & cheap
chat-model-group-more = More models
chat-model-experimental = Experimental
# $model is the model display name; include its catalog badge in the accessible row name.
chat-model-experimental-row = { $model }, Experimental
# Composer toggle for models that advertise a fast-tier variant.
chat-fast = Fast
# $ratio is a billing-derived cost multiplier such as "8x".
chat-fast-cost-uniform = { $ratio } usage cost
# $ratio is the base input/output cost multiplier (e.g. "8x"); $cached is the cached-input multiplier (e.g. "4x").
chat-fast-cost-cached = { $ratio } usage cost ({ $cached } cached)
# $input is the input-token cost multiplier (e.g. "5x"); $output is the output-token cost multiplier (e.g. "8x").
chat-fast-cost-split = { $input } input / { $output } output cost
chat-fast-cost-higher = Higher usage cost
# $speed is the server-supplied speed multiplier label such as "~3x".
chat-fast-speed-faster = { $speed } faster
chat-fast-speed-generic = Faster responses
# $speed is a localized speed phrase (e.g. "~3x faster"); $cost is a localized cost phrase (e.g. "8x usage cost").
chat-fast-tooltip-on = Fast mode on · { $speed } · { $cost }
# $speed is a localized speed phrase (e.g. "~3x faster"); $cost is a localized cost phrase (e.g. "8x usage cost").
chat-fast-tooltip-on-experimental = Fast mode on · { $speed } · { $cost } · Experimental
# $speed is a localized speed phrase (e.g. "~3x faster"); $cost is a localized cost phrase (e.g. "8x usage cost").
chat-fast-tooltip-off = Fast mode · { $speed } · { $cost }
# $speed is a localized speed phrase (e.g. "~3x faster"); $cost is a localized cost phrase (e.g. "8x usage cost").
chat-fast-tooltip-off-experimental = Fast mode · { $speed } · { $cost } · Experimental
# $speed is a localized speed phrase (e.g. "~3x faster"); $cost is a localized cost phrase (e.g. "8x usage cost").
chat-fast-tooltip-locked = Fast mode (Max) · { $speed } · { $cost } · Upgrade to Max
# $speed is a localized speed phrase (e.g. "~3x faster").
chat-fast-tooltip-locked-no-cost = Fast mode (Max) · { $speed } · Upgrade to Max
chat-model-new = New
# $model is the model display name; include its catalog badge in the accessible row name.
chat-model-new-row = { $model }, New
chat-model-popular = Popular
# $model is the model's name. The model row's accessible name when it carries the Popular badge.
chat-model-popular-row = { $model }, Popular
# $count is the number of integrations turned on for the task. Shown beside a
# puzzle icon in the composer; as it changes only the number should change.
chat-integrations-on = { $count ->
    [0] No integrations
    [one] { $count } integration
   *[other] { $count } integrations
}
# $names is the comma-separated list of integrations turned on for the task.
chat-integrations-on-tooltip = On for this task: { $names }
chat-integrations-turn-on = Turn on integrations for this task
# Heading of the list of integrations a task can switch on.
chat-integrations-for-task = Integrations for this task
# The attach popover's drop zone, titled with chat-attach: its title while files are over it, and the line under it.
chat-attach-drop = Drop to attach
chat-attach-or-drop = or drop them here
# Followed by the paste shortcut, such as ⌘V.
chat-attach-paste = Paste an image with
# The send button while a turn runs and a message is drafted: it waits for the next turn.
chat-queue = Queue
chat-listening = Listening
chat-transcribing = Transcribing…
# $count is the number of running agents.
chat-agents-running = { $count } running
chat-folder-choose = Choose a project folder
chat-folder-parent = Back to parent folder
chat-folder-go = Go
chat-folder-home = Home
chat-folder-hide-hidden = Hide hidden folders
chat-folder-show-hidden = Show hidden folders
chat-folder-list-label = Folders — Enter opens the highlighted folder
chat-folder-empty = No folders here
chat-folder-previous = Previous folders
chat-folder-more = More folders
chat-folder-loading = Loading folders…
chat-folder-creating = Creating folder…
chat-folder-opening = Opening project…
chat-folder-create = Create
chat-folder-cancel-new = Cancel new folder
chat-folder-new = New folder
chat-folder-use = Use folder
chat-folder-path-required = Enter a folder path, or choose Home.
chat-folder-name-required = Enter a name for the new folder.
# $error is an untranslated diagnostic.
chat-folder-open-error = Could not open folder: { $error }
# $error is an untranslated diagnostic.
chat-folder-create-error = Could not create folder: { $error }
# $error is an untranslated diagnostic.
chat-folder-use-error = Could not use folder: { $error }
chat-folder-name = Folder name
chat-folder-path = Folder path
# $path is a folder path.
chat-folder-shown = Folders shown: { $path }
chat-full-output = Show full output
chat-conversation = Conversation
chat-history-loading = Loading history…
chat-history-newer = Load newer messages
chat-jump-latest = Jump to latest
chat-image-unavailable = Image unavailable
chat-background = background
chat-stop = Stop
chat-billing-open = Open Billing
chat-usage-limit-title = Out of usage
chat-usage-limit-body = See your options in Billing so you can keep working.
chat-question-label = Question from Maple
chat-permission-label = Allow this action?
# $agent is the provider name and subagent ID, such as Maple (maple-1).
chat-subagent-permission-label = Allow { $agent } to do this?
chat-permission-allow = Allow once
chat-permission-deny = Deny
chat-permission-note-placeholder = Or tell Maple what to do instead…
# $mode is the name of the task's permission mode, for example Auto.
chat-permission-mode-hint = { $mode } asks before actions like this
chat-permission-reason-secrets = This reads secrets or credentials.
chat-permission-reason-secrets-leaving = This could send secrets off this computer.
chat-permission-reason-sends-out = This sends or publishes something outside this computer.
chat-permission-reason-remote-code = This runs code from the network.
chat-permission-reason-rewrites-history = This rewrites shared version-control history.
chat-permission-reason-discards-work = This throws away uncommitted work.
chat-permission-reason-disables-safeguards = This turns off a safety check.
chat-permission-reason-destructive = This could destroy data that can't be recovered.
chat-permission-reason-changes-project = This changes files in the project.
chat-permission-reason-changes-outside-project = This changes something outside the project.
chat-permission-reason-uncertain = Maple isn't sure this is safe to run.
chat-permission-reason-unavailable = Maple couldn't check this action.
chat-permission-reason-too-long = This action is too long for Maple to check.
chat-thinking-label = Maple is thinking
chat-turn-working = Maple is working
chat-turn-writing = Maple is writing
chat-turn-waiting = Waiting for you
chat-turn-worked = Worked
# $seconds is a whole number of seconds, under 60.
chat-turn-worked-seconds = Worked for { $seconds }s
# $minutes is a whole number of minutes; $seconds is the rest, under 60.
chat-turn-worked-minutes = Worked for { $minutes }m { $seconds }s
# $count is the number of files a turn changed.
chat-turn-files-changed = { $count ->
    [one] { $count } file changed
   *[other] { $count } files changed
    }
# $count is the number of tool and thinking steps in one activity chunk.
chat-activity-steps =
    { $count ->
        [one] { $count } step
       *[other] { $count } steps
    }
chat-settings = Settings
chat-usage = Usage
chat-usage-unavailable = Usage unavailable
chat-retry-save-remote = Retry saving from Maple on that computer.
chat-retry-save = Retry saving
chat-show-sidebar = Show sidebar
chat-empty-title = Work on anything...
chat-empty-private = Encrypted and private at every step
chat-transcript = Transcript
chat-answer-placeholder = Something else…
# $name is a project folder name.
chat-trust-title = Trust { $name }?
# $name is a project folder name.
chat-remove-title = Remove { $name }?
chat-trust-keep = Keep untrusted
chat-trust-allow = Trust project
chat-remove = Remove
chat-delete = Delete
chat-delete-title = Delete this task?
chat-trust-saved = Project trusted: its skills and guidance are available to new tasks
chat-trust-denied = Project kept untrusted
chat-trust-description = Trusting a project lets Maple use project-provided guidance, including agent skills. These instructions can influence how agents work and use tools. You can change this choice later from the project's menu.
chat-remove-description = The project leaves the sidebar and its tasks move to Archived, where you can restore them. No files are deleted.
chat-delete-description = The task and its transcript are deleted for good. Files the agent wrote in the project stay where they are.
chat-select-task = Select task
# $count is the number of selected tasks.
chat-selected-task-count =
    { $count } { $count ->
        [one] task selected
       *[other] tasks selected
    }
chat-clear-task-selection = Clear task selection
chat-task-selected = Selected for bulk action
chat-delete-selected-tasks-title = Delete selected tasks?
# $count is the number of tasks that this confirmation will delete.
chat-delete-selected-tasks-description =
    { $count ->
        [one] This will permanently delete 1 task. This cannot be undone.
       *[other] This will permanently delete { $count } tasks. This cannot be undone.
    }
# $count is the number of tasks that the button will delete.
chat-delete-selected-tasks =
    { $count ->
        [one] Delete 1 task
       *[other] Delete { $count } tasks
    }
chat-bulk-delete-in-progress = A bulk deletion is already in progress.
# $count is the number of tasks deleted successfully.
chat-bulk-delete-complete =
    { $count ->
        [one] Deleted 1 task.
       *[other] Deleted { $count } tasks.
    }
# $deleted is the number deleted, $total is the selected count, $failed is the number refused or otherwise not deleted, and $error is the first failure detail.
chat-bulk-delete-incomplete = Deleted { $deleted } of { $total } tasks; { $failed } could not be deleted. { $error }
chat-settle = Settle
chat-archive = Archive
chat-unpin-task = Unpin task
chat-pin-task = Pin task
chat-rename-task = Rename task
chat-settle-task = Settle task
chat-archive-task = Archive task
chat-reopen-task = Reopen task
chat-delete-task = Delete task
chat-rename-project = Rename project
chat-open-folder = Open folder
chat-untrust-project = Untrust project
chat-move-up = Move up
chat-move-down = Move down
chat-remove-project = Remove project
chat-clear-search = Clear search
chat-no-tasks = No tasks
chat-nothing-matches = Nothing matches
chat-search-again = Try another search
chat-archived = Archived
chat-view-options = View options
chat-group-by = Group tasks by
chat-sort-by = Sort tasks by
chat-sidebar = Sidebar
chat-new-project-on = New project on
chat-connecting = Connecting…
chat-offline = Offline
chat-project-options = Project options
chat-task-options = Task options
chat-task-running = Running
chat-task-needs-you = Waiting for your answer
chat-task-failed = Last run failed
chat-task-finished-unseen = Finished, not opened yet
# $status is one of the task status labels above; $details is the task's project and computer names, not translated.
chat-task-status-details = { $status }. { $details }
chat-more = More
chat-rename = Rename
chat-unpin = Unpin
chat-pinned = Pinned
chat-active = Active
chat-settled = Settled
chat-tasks = Tasks
chat-search-tasks = Search tasks
chat-name = Name
# $name is a project folder name.
chat-new-task-in = New task in { $name }
chat-slash-btw = Ask a side question; the task does not see it
chat-slash-compact = Summarize the conversation to free context
chat-slash-new = Start a new task
chat-slash-pin = Pin or unpin this project
chat-slash-model = Pick the model; add a name to filter
chat-slash-help = Show the available commands
chat-new-task-title = New Task
chat-choose-folder = Choose folder
chat-feedback-invalid-length = Please enter between 1 and 5,000 characters.
chat-send-switched-recall = Message not sent: another task was opened first. Press Up in the composer to recall it
chat-send-switched-restored = Message not sent: another task was opened first. It is back in the composer
chat-commands-help = Type / to list commands. Built-ins: /btw, /compact, /new, /pin, /model, /help. Skills appear as /name.
chat-skill-send-restored = Skill not sent while the previous send is settling. The command is restored; send it again when ready.
chat-skill-send-retained = Skill not sent while the previous send is settling. The command is retained; press Up in an empty composer to recall it.
chat-wait-upload = Wait for the current file upload or cancel it before sending more files. Text can still be queued or sent to the running task.
chat-checking-send = Checking the previous send before another message can be sent.
chat-send-interrupted-restored = The host restarted before recording this send’s result. It may have taken effect. Your draft is restored; check the task before sending again.
chat-send-failed-restored = The send did not complete successfully. Your draft is restored; check the task before sending again.
chat-send-interrupted-retained = The host restarted before recording this send’s result; it may have taken effect. You can continue. The original draft is retained; open its task with an empty composer to recover it.
chat-send-failed-retained = The failed draft is retained. You can continue; open its task with an empty composer to recover it.
chat-send-unknown = Send outcome is still unknown. Your message and files are retained; Maple will check again after reconnecting.
# $message is the underlying error, which may be untranslated.
chat-compaction-failed = Compaction failed: { $message }
chat-nothing-to-compact = Nothing to compact yet
chat-already-compacting = This task is already compacting
# $query is the text the user typed.
chat-no-model-match = No model matches “{ $query }”
# $message is the underlying error, which may be untranslated.
chat-answer-failed = Could not deliver the answer: { $message }
# $message is the underlying error, which may be untranslated.
chat-mode-failed = Could not change the mode: { $message }
# $mode is the mode now active on the task, such as Auto.
chat-mode-changed-elsewhere = This task changed on another computer — now using { $mode }. Choose again to change it.
# $mode is the mode still active on the task, such as Read only.
chat-mode-change-not-saved = The mode change could not be confirmed; this task is still using { $mode }.
chat-mode-wait-before-send = Wait for the permission mode change to finish before sending.
# $mode is the mode now active on the task, such as Read only.
chat-send-mode-changed-restored = Message not sent: permissions changed to { $mode }. Your draft is restored.
# $mode is the mode now active on the task, such as Read only.
chat-send-mode-changed-retained = Message not sent: permissions changed to { $mode }. Your draft is retained.
chat-compacting-wait = This task is compacting; wait for it to finish.
# Rewind cuts the conversation back to before a sent prompt.
chat-rewind = Rewind
chat-rewind-label = Rewind to this prompt
chat-rewind-title = Rewind to this prompt?
chat-rewind-body = The prompt and everything after it will be removed from the conversation.
chat-rewind-actions-kept = File edits and other actions already taken stay as they are.
chat-rewind-attachments = Attachments won't come back. Add them again before sending.
chat-rewind-draft-replaced = The draft in the message box will be replaced.
chat-rewind-busy = The task is busy. Wait for it to finish, then try again.
chat-rewind-target-changed = That prompt is no longer in the conversation. The transcript was reloaded.
chat-rewind-before-compaction = That prompt is before the last compaction, so it can't be rewound to.
chat-rewind-unsupported-task = This task can't be rewound.
chat-rewinding = Rewinding…
chat-rewinding-wait = A rewind is already in progress. Wait for it to finish.
chat-btw-no-attachments = Side questions cannot include attachments. Remove them or send in the main thread.
chat-remote-update-action = Update remote computer…
# $message is the underlying error, which may be untranslated.
chat-mode-pick-dropped = Could not change the mode: the connection dropped before the change was sent. Pick it again.
chat-copy-link = Copy Link
chat-copy = Copy
chat-select-all = Select all
chat-close = Close
chat-settings-menu-update = Settings menu, update available
chat-settings-menu = Settings menu
chat-all-settings = All settings
chat-update-error = Update failed
# $version is the application version, not translated.
chat-update-error-detail = Couldn’t install { $version }
chat-update-restart = Restart to finish update
chat-update-available = Update available
# $version is the application version, not translated.
chat-update-ready = Maple { $version } is ready
chat-update-ready-detail = Restart to install
# $version is the application version, not translated.
chat-update-available-version = Maple { $version } is available
chat-update-available-detail = Download it from About.
chat-store-updating = Updating local data…
chat-host-unavailable = The Maple host is unavailable. Waiting to reconnect automatically. No message was resent.
# $message is the underlying error, which may be untranslated.
chat-runtime-start-failed = Runtime failed to start: { $message }
# $error is an untranslated diagnostic.
chat-host-reload-failed = Could not reload host state: { $error }. Retrying automatically.
# $error is an untranslated diagnostic.
chat-thinking-save-failed = Could not save the thinking level: { $error }
chat-composer-placeholder = Ask Maple to work in this folder…
# The composer's placeholder in a task between turns.
chat-composer-placeholder-reply = Reply to Maple…
# The composer's placeholder while a turn runs: a message sent now waits for the next turn.
chat-composer-placeholder-queue = Queue a follow-up…
chat-side-thread-placeholder = Ask a side question (Esc to leave the thread)…
chat-queue-edit-placeholder = Edit the queued message, then send to keep its place. Escape discards.
chat-status-failed = failed
chat-status-stopped = stopped
chat-status-running = running
chat-status-done = done
chat-status-allowed = allowed
chat-status-denied = denied
chat-status-waiting = waiting
chat-starting-agent = Starting
chat-commands = Commands
chat-files = Files
chat-input-requested = Input requested
chat-question-next-hint = Select all that apply, then choose Next.
chat-question-answer-hint = Select all that apply, then choose Answer.
chat-next = Next
chat-answer = Answer
chat-skip = Skip
chat-you = You
# $count is a completed/total ratio, for example 2/5.
chat-plan-done = Plan, { $count } done
# $position is the current question number; $count is the total.
chat-question-position = Question { $position } of { $count }
chat-preparing = Preparing…
chat-speak = Speak
chat-attachment-file = File
chat-attachment-image = Image
chat-attachment-text = Text

# Queue and upload status; counts are numbers, and gi is a literal Vim command.
chat-vim-count-cap = Application Vim count capped at 999999
chat-no-annotations = No annotations are available in this preview
chat-enable-composer-vim = Enable composer Vim to use gi
chat-composer-vim-unavailable = Composer Vim is unavailable
chat-no-copy-text = The selected item has no visible text to copy
chat-no-assistant-item = No assistant item is available
chat-queue-changed = The queued message changed; try again
chat-queue-editing = Editing in the composer…
# $count is the number of queued messages.
chat-queue-count = { $count } queued for after this turn
chat-upload-wait-recovery = Files ready · waiting for the host to recover
chat-upload-wait-send = Files ready · waiting for the previous send
# $completed is the number of files uploaded; $count is the total.
chat-upload-progress = Uploading files · { $completed } of { $count }
chat-upload-cancelling = Cancelling upload…
chat-send-uncertain = Delivery is uncertain. Your message and files are retained while Maple checks the host; nothing will be resent.
chat-sending-message = Sending message
chat-waiting-response = Waiting for response
chat-waiting-response-progress = Waiting for response…

# $count is the maximum number of files.
chat-attachment-limit = Attach at most { $count } files at a time
chat-image-plan = Image attachments need a Pro, Max, or Team plan

# Sidebar grouping, sorting, and paging.
chat-connections = Connections
chat-group-project = Project
chat-group-connection = Connection
chat-group-status = Status
chat-group-list = In one list
chat-sort-updated = Last updated
chat-sort-manual = Manual order
chat-new-project-button = New project
# $count is the number of archived tasks.
chat-archived-count = Archived tasks { $count }
chat-page-pinned-loading = Loading pinned tasks…
chat-page-pinned-retry = Retry pinned tasks
chat-page-pinned-more = Load more pinned tasks
chat-page-active-loading = Loading active tasks…
chat-page-active-retry = Retry active tasks
chat-page-active-more = Load more active tasks
chat-page-settled-loading = Loading settled tasks…
chat-page-settled-retry = Retry settled tasks
chat-page-settled-more = Load more settled tasks
chat-page-archived-loading = Loading archived tasks…
chat-page-archived-retry = Retry archived tasks
chat-page-archived-more = Load more archived tasks
chat-page-search-loading = Loading search results…
chat-page-search-retry = Retry search results
chat-page-search-more = Load more search results
chat-page-projects-loading = Loading projects…
chat-page-projects-retry = Retry projects
chat-page-projects-more = Load more projects

# Usage footer; plan and reset are localized display values.
chat-usage-unavailable-label = Usage unavailable. Open Usage settings
# Screen reader label. $percent is a number from 0 to 100. $plan is the plan name. $reset is a formatted date or a phrase such as "in 3 days".
chat-usage-label = Usage, { $percent } percent used. { $plan }, resets { $reset }. Open Usage settings
# $percent is a number from 0 to 100.
chat-usage-percent = { $percent }% used
# $reset is a formatted date or a phrase such as "in 3 days".
chat-usage-reset = Resets { $reset }
# Screen reader label when the account has extra credits. $percent is a number from 0 to 100. $plan is the plan name. $reset is a formatted date or a phrase such as "in 3 days", "Tomorrow" or "Monthly". $credits is the extra credit balance with thousands separators, such as "984,534".
chat-usage-label-credits = Usage, { $percent } percent used. { $plan }, resets { $reset }. Extra credits, { $credits } left. Open Usage settings
# Credits bought on top of the plan; they extend it once its allowance is used up.
chat-usage-extra-credits = Extra credits
# $credits is the extra credit balance with thousands separators, such as "984,534".
chat-usage-credits-left = { $credits } left
# Under the balance while the plan's allowance is used up and extra credits extend it.
chat-usage-credits-in-use = In use until your plan resets.
# Under the balance while the plan still has allowance left.
chat-usage-credits-next = Used once your plan runs out.

# Shared with native desktop computer presentation.

# Computer paging; name is the computer name, label is a localized paging action.
chat-loading-archive-count = Loading archived task count…
chat-loading-projects = Loading projects…
chat-loading-tasks = Loading tasks…
chat-loading-archived = Loading archived tasks…
chat-no-projects = No projects yet
chat-more-tasks = more tasks
# $name is a computer name.
chat-more-from = more from { $name }
# $name is a computer name.
chat-archive-count-from = archived task count from { $name }
# $name is a computer name.
chat-more-archived-from = more archived tasks from { $name }
# $label is a translated paging action.
chat-load-tasks-retry = Could not load tasks — retry { $label }

## Transcript chrome and notifications. Title/name/action are unmodified user or provider text.
# $name is a computer name.
chat-new-project-on-computer = New project on { $name }
chat-output-unsaved = Full output is available after this message is saved.
chat-output-changed = The output changed; reopen it.
chat-output-budget = Full output exceeds the current 32 MiB view budget.
chat-notification-question = Maple has a question
chat-notification-permission = Maple needs your OK
chat-notification-respond = Open Maple to respond.
chat-notification-finished = A task finished. Open Maple to view it.
# $title is the unmodified task title.
chat-notification-task-finished = “{ $title }” finished
chat-task = Task
chat-month-1 = Jan
chat-month-2 = Feb
chat-month-3 = Mar
chat-month-4 = Apr
chat-month-5 = May
chat-month-6 = Jun
chat-month-7 = Jul
chat-month-8 = Aug
chat-month-9 = Sep
chat-month-10 = Oct
chat-month-11 = Nov
chat-month-12 = Dec
# $action is unmodified provider text describing the request.
chat-external-permission = waiting for you to { $action }
chat-external-not-approved = Not approved
# $action is the unmodified command, path, or other action the agent requested.
chat-external-declined = { $action } — You declined this.
# $action is the requested action. $note is the user’s unmodified explanation.
chat-external-declined-with-note = { $action } — You declined this: { $note }
# $action is the unmodified action that needed approval.
chat-external-no-approval-interface = { $action } — No connected app could ask for approval.
chat-external-mode-change-refused = Maple kept the agent in the task’s permission mode.
# $code is a process exit code. Keep the leading space.
chat-command-exit = { " " }(exit { $code })
# $month is a translated month name; $day is a number; $time is the time as HH:MM.
chat-message-date = { $month } { $day }, { $time }

## Local operation errors; error is an unmodified underlying diagnostic.
# $name is an integration name; $project is a project name; $error is an untranslated diagnostic.
chat-project-integration-save-failed = Could not save { $name } for { $project }: { $error }
# $error is an untranslated diagnostic.
chat-file-dialog-failed = Could not open the file dialog: { $error }
# Titles of the system file dialog on Linux.
file-dialog-open-files = Open Files
file-dialog-open-folder = Open Folder
chat-sidebar-order-too-large = This sidebar order is too large to save

# Attachment preparation; name is the original filename, error is an external diagnostic.
chat-attachment-stopped = Attachment preparation stopped
# $error is an untranslated diagnostic.
chat-attachment-failed = Attachment preparation failed: { $error }
chat-image-too-large = Images must be 10 MiB or smaller
# $name is a file name.
chat-image-name-too-large = { $name } is larger than 10 MiB
# $name is a file name.
chat-image-unsupported = { $name } is not a PNG, JPEG, or WebP image

# Computer connection presentation.
chat-remote-computer = Remote computer
chat-computer-update-required = Update required — select to retry after updating
chat-computer-reconnect = Offline — select to reconnect

# Task cancellation, Vim mode indicators, and queued-message actions.
chat-vim-normal = NORMAL
chat-vim-insert = INSERT
chat-vim-visual-line = VISUAL LINE
chat-vim-visual = VISUAL
chat-queue-send-now = Send queued message now
chat-queue-edit = Edit queued message
chat-queue-remove = Remove queued message
chat-queue-discard = Discard queued message edit
chat-task-cancelled = The task was cancelled
chat-agent-task-cancelled = The agent task was cancelled
chat-remote-computer-settings = Remote computer settings…

# Speech and file-manager operation failures.
chat-transcription-cancelled = Transcription was cancelled
chat-speech-cancelled = Text-to-speech was cancelled
# $error is an untranslated diagnostic.
chat-open-folder-failed = Could not open the folder: { $error }

## Runtime timeline presentation
# Names, commands, paths and other detail arguments remain original content.
runtime-timeline-thinking = Thinking
runtime-timeline-notice = Agent notice
runtime-timeline-compacted = Context compacted
runtime-timeline-branch-summary = Branch summary
runtime-timeline-stopped = Stopped by user
runtime-timeline-compacted-body = Earlier messages were summarized to make room in the context.
# $name is a skill name, not translated.
runtime-timeline-skill-loading = Loading skill: { $name }
# $name is a skill name, not translated.
runtime-timeline-skill-loaded = Loaded skill: { $name }
# $name is a skill name, not translated.
runtime-timeline-skill-failed = Couldn’t load skill: { $name }
# $name is a tool name; $detail is unmodified tool input.
runtime-timeline-tool-detail = { $name }: { $detail }
runtime-timeline-terminal = Terminal
runtime-timeline-editor = Editor
runtime-timeline-web-search = Web Search
runtime-timeline-read-file = Read file
runtime-timeline-write-file = Write file
runtime-timeline-list-files = List files
runtime-timeline-find-files = Find files
runtime-timeline-search = Search

## Runtime host failures
runtime-error-store-locked = Maple is locked. Open Maple or run `maple-agent unlock`, then try again.
runtime-error-store-setup = Maple needs local store setup. Open Maple to continue.
runtime-error-store-busy = Maple is finishing a local store operation. Try again when it finishes.
runtime-error-store-damaged = Maple's local store needs attention. Open Maple to continue.
runtime-error-host-disconnected = Host disconnected
runtime-error-host-updated = Maple has been updated. Quit and reopen Maple to continue.
runtime-error-local-desktop = Store lifecycle commands require the local desktop
runtime-error-remote-permissions-unsupported = Update Maple on the remote computer first.
runtime-error-remote-permissions-unconfirmed = Could not check the remote computer. Try again, or update Maple there.
runtime-error-remote-update-required = Update Maple on the paired computer to continue.
runtime-error-remote-task-settings-unsupported = Update Maple on the remote computer to change task settings or send messages.
runtime-error-remote-task-settings-unconfirmed = Could not confirm this remote computer’s version. Try again, or update Maple there.
runtime-error-remote-tools-unsupported = Update Maple on the remote computer to choose its tools from here.
runtime-error-remote-tools-unconfirmed = Could not check the remote computer's tools. Try again, or update Maple there.
runtime-error-remote-task-files-unsupported = Update Maple on the remote computer to download files from it.
runtime-error-remote-task-files-unconfirmed = Could not check whether the remote computer can send files. Try again, or update Maple there.
runtime-error-remote-rewind-unsupported = Update Maple on the remote computer to rewind tasks.
runtime-error-remote-rewind-unconfirmed = Could not confirm that the remote computer can rewind tasks. Try again.
runtime-error-task-file-missing = Maple could not find this file in the task's folder.
runtime-error-task-file-outside = Maple opens only files inside the task's folder.
runtime-error-task-file-folder = A folder cannot be downloaded from another computer.
# $limit_mb is a whole number of megabytes.
runtime-error-task-file-too-large = Files larger than { $limit_mb } MB cannot be downloaded from another computer.
runtime-error-task-file-changed = The file changed while it downloaded. Try again.

# $name is a model name, not translated.
runtime-timeline-model-switched = Switched to { $name }
runtime-timeline-fast-mode-on = Fast mode on
runtime-timeline-fast-mode-off = Fast mode off
runtime-error-email-required = Enter an email address
runtime-error-password-required = Enter a password
runtime-error-account-id = That is not a valid account ID
runtime-error-api-authentication = Maple API authentication failed
runtime-error-login = Sign in failed. Check your email and password.
runtime-error-guest-login = Sign in failed. Check your account ID and password.
runtime-timeline-agent-start = External agent: start
runtime-timeline-agent-send = External agent: continue
runtime-timeline-agent-status = External agent: status
runtime-timeline-agent-cancel = External agent: stop
runtime-timeline-agent-providers = External agent: providers
runtime-timeline-agent-models = External agent: models
runtime-timeline-subagent-start = Maple subagent: start
runtime-timeline-subagent-send = Maple subagent: continue
runtime-timeline-subagent-status = Maple subagent: status
runtime-timeline-subagent-cancel = Maple subagent: stop

# External-agent identifiers and provider names remain unchanged.
runtime-timeline-external-undelivered = The task could not be resumed. Send a message to read the agent's result.
# $name is the external agent name and $provider is its provider. Neither is translated.
runtime-timeline-external-completed = External agent { $name } ({ $provider }) finished.
# $name is the external agent name and $provider is its provider. Neither is translated.
runtime-timeline-external-failed = External agent { $name } ({ $provider }) failed.
# $name is the external agent name and $provider is its provider. Neither is translated.
runtime-timeline-external-cancelled = External agent { $name } ({ $provider }) was interrupted.
# $name is the Maple subagent ID and $model is its model name. Neither is translated.
runtime-timeline-subagent-completed = Maple subagent { $name } ({ $model }) finished.
# $name is the Maple subagent ID and $model is its model name. Neither is translated.
runtime-timeline-subagent-failed = Maple subagent { $name } ({ $model }) failed.
# $name is the Maple subagent ID and $model is its model name. Neither is translated.
runtime-timeline-subagent-cancelled = Maple subagent { $name } ({ $model }) was interrupted.

runtime-error-host-disconnected-current = The Maple host disconnected

runtime-error-host-disconnected-before-send = The Maple host disconnected before this operation was sent.

runtime-error-host-disconnected-retry = The Maple host disconnected. Reconnect before retrying.

runtime-error-request-encoding = Could not encode host request

runtime-error-request-parameters = Invalid host request parameters

runtime-error-response-encoding = Could not encode host response

runtime-error-updater-response-encoding = Could not encode desktop updater response

runtime-error-account-id-required = Enter your account ID

# Preserve the source labels of built-in file tools; their path detail stays visible.
runtime-timeline-builtin-read = read
runtime-timeline-builtin-edit = edit
runtime-timeline-builtin-write = write

runtime-timeline-error-authentication = Authentication failed
runtime-timeline-error-credits = Credits exhausted
runtime-timeline-error-context = Context limit exceeded
runtime-timeline-error-agent = Agent error
runtime-timeline-error-usage = Out of usage

## Runtime local-store failures
runtime-error-key-damaged = Maple's key file is damaged.
runtime-error-key-mismatch = Maple's key file doesn't match its data.
runtime-error-key-wrong-password = That password didn't unlock Maple.
runtime-error-key-invalid-password = The unlock password is too long or invalid.
runtime-error-key-weak-password = Choose a stronger unlock password.
runtime-error-key-memory-lock = Maple couldn't protect its encryption key in memory.
runtime-error-key-random = Maple couldn't obtain secure random bytes.
runtime-error-key-unsafe-path = Maple's key file location isn't private and safe.
runtime-error-key-io = Maple couldn't read or save its key file.
runtime-error-key-sync-pending = The new unlock password took effect, but Maple couldn't confirm its key file was synchronized. Keep both passwords until synchronization finishes.
runtime-error-lifecycle-cancelled = The local store operation was cancelled.
runtime-error-lifecycle-confirmation = Type the confirmation exactly to continue.
runtime-error-lifecycle-space = Maple needs room for a second copy of its local store.
runtime-error-lifecycle-verification = Maple couldn't finish checking the replacement store. Retry the operation.
runtime-error-lifecycle-generation = Maple found conflicting local store generations.
runtime-error-lifecycle-recovery = Maple couldn't finish the store change. Keep the passwords used for this change and restart Maple to finish recovery.
runtime-error-storage-locked = Maple's local store is locked
runtime-error-storage-setup = Maple's local store needs setup
runtime-error-storage-busy = Maple's local store is busy
runtime-error-storage-disk-full = Maple could not save because the disk is full
runtime-error-storage-damaged = Maple's local store is damaged
runtime-error-storage-not-found = The local record was not found
runtime-error-storage-conflict = The local record conflicts with saved data
runtime-error-storage-epoch = The local history changed; reload its latest page
runtime-error-storage-input = The local store request is invalid
runtime-error-storage-data = The local store contains invalid data
runtime-error-storage-unsafe-path = The local store path is not private and safe
runtime-error-storage-filesystem = The local store needs a local filesystem; set XDG_DATA_HOME to a local directory
runtime-error-storage-schema = The local store schema does not match Maple
runtime-error-storage-newer = The local store was written by a newer Maple
runtime-error-storage-epoch-schema = The local store uses a schema this Maple version cannot open
runtime-error-storage-database = The local database operation failed
runtime-error-storage-io = The local store file operation failed
runtime-error-refusal-newer = This local store requires a newer Maple version. Update Maple and reopen this store.
runtime-error-refusal-schema = This Maple version cannot open this local store schema. Use a compatible Maple build and keep the store folder intact.
runtime-error-refusal-filesystem = This local store needs a local disk. Close Maple, keep the original folder, and copy this store to a private local folder before restarting with that data location.
runtime-error-refusal-path = This local store is not in a private, safe folder. Close Maple and use a private local copy with the correct ownership and permissions.
runtime-error-refusal-operation = This Maple version cannot resume this local store operation. Keep the store folder intact and reopen it with a compatible Maple build.
runtime-error-refusal-unavailable = Maple could not open this local store. Check disk space and access permissions, then restart Maple.
runtime-error-passwords-already-unlocked = Maple local data is already unlocked.
runtime-error-passwords-unlock-validation = Unlock validation did not finish
runtime-error-passwords-reset-unknown = Unknown local store reset
runtime-error-passwords-reset-worker = Local store reset did not finish
runtime-error-passwords-request = Invalid local store request
runtime-error-passwords-response = Could not encode local store response
runtime-error-passwords-setup-ack = Local store setup acknowledgement did not finish
runtime-error-passwords-calibration = Password calibration did not finish
runtime-error-passwords-generator = Passphrase generator is unavailable
runtime-error-passwords-expired = Generate a new passphrase or choose your own password.
runtime-error-passwords-generate-new = Generate a new passphrase.
runtime-error-passwords-unlock-worker = Unlock did not finish
runtime-error-passwords-change-worker = Password change did not finish
runtime-error-passwords-remove-worker = Password removal did not finish
runtime-error-passwords-setup-worker = Local store setup did not finish
runtime-error-passwords-operation = Unknown local store operation
runtime-error-repair-request = Invalid local recovery request
runtime-error-repair-response = Could not encode local recovery response
runtime-error-repair-preview = Review a new recovery preview.
runtime-error-repair-damaged = Recovery requires a damaged local store.
runtime-error-repair-unavailable = Local recovery is unavailable
runtime-error-repair-busy = A local recovery operation is already running.
runtime-error-repair-review = Review the recovery summary before saving.
runtime-error-repair-native = Local recovery changes are unavailable until native validation is complete.
runtime-error-repair-large = The recovery loss report is too large to review safely.
runtime-error-repair-operation = Unknown local recovery operation
runtime-error-repair-worker = The local recovery worker did not finish
runtime-error-repair-page = Invalid recovery loss report page.
runtime-error-repair-confirmation = Type SAVE READABLE DATA exactly to save readable data.
# $required_mib is a number of mebibytes.
runtime-error-key-memory = This computer doesn't have enough free memory to unlock Maple (it needs { $required_mib } MiB).

## Runtime folders, attachments, and paging
runtime-error-folder-browser-worker = Folder browser worker did not complete
runtime-error-folder-create-worker = Folder creation worker did not complete
runtime-error-folder-unicode = This folder path is not valid Unicode
runtime-error-folder-long = This folder path is too long
runtime-error-folder-path = Enter a valid absolute folder path
runtime-error-folder-absolute = Enter an absolute folder path on this computer
runtime-error-folder-missing = This folder no longer exists
runtime-error-folder-permission = Permission denied for this folder
runtime-error-folder-exists = A file or folder with this name already exists
runtime-error-folder-directory = This path is not a folder
runtime-error-folder-access = Could not access this folder
runtime-error-folder-home = This computer's home folder is unavailable
runtime-error-folder-cursor = Invalid folder page cursor
runtime-error-folder-encode = Could not encode folder page
runtime-error-folder-large = This folder entry is too large to display
runtime-error-folder-many = This folder has too many entries to browse. Enter a child folder's full path.
runtime-error-folder-name = Enter one folder name without path separators
runtime-error-folder-documents = This computer's documents folder is unavailable
runtime-error-folder-scratch-worker = Project creation worker did not complete
runtime-error-folder-unique = Could not create a unique project folder. Try again.
runtime-error-attachment-open = The staged attachment could not be opened
runtime-error-attachment-inspect = Could not inspect the attachment
runtime-error-attachment-regular = Attachments must be regular files of at most 30 MiB
runtime-error-attachment-read = Could not read the attachment
runtime-error-attachment-large = Attachment exceeds the 30 MiB limit
runtime-error-attachment-changed = Attachment changed while preparing it
runtime-error-attachment-worker = Attachment worker did not complete
runtime-error-attachment-store = Local store is unavailable
runtime-error-attachment-request = Invalid attachment import parameters
runtime-error-attachment-staged-read = Could not read staged attachment
runtime-error-attachment-encode = Could not encode attachment
runtime-error-attachment-operation-request = Invalid attachment operation
runtime-error-attachment-operation = Unknown attachment operation
runtime-error-attachment-operation-encode = Could not encode attachment operation
runtime-error-paging-store = Local store is unavailable
runtime-error-paging-worker = Local store worker did not complete
runtime-error-paging-request = Invalid host paging parameters
runtime-error-paging-encode = Could not encode host page
runtime-error-paging-timestamp = Project metadata has an invalid timestamp
runtime-error-paging-queue = The queued message is no longer available
runtime-error-paging-operation = Unknown Maple paging operation
runtime-error-paging-navigation-budget = Navigation metadata exceeds its serialized page budget
runtime-error-paging-open-budget = Invalid open-task page budget
runtime-error-paging-row-limit = Invalid open-task row limit
runtime-error-paging-reply-budget = Host reply exceeds its serialized page budget
runtime-error-paging-changed = Task history changed while it was opening; try opening it again
runtime-error-paging-queue-budget = Queued-message metadata exceeds the page budget
runtime-error-paging-bounded-encode = Could not encode bounded host reply

runtime-timeline-error-usage-body = You've run out of usage. See your options in Billing so you can keep working.

## Runtime account deletion
runtime-error-deletion-prepare = Could not prepare account deletion
runtime-error-deletion-credentials = Could not prepare account deletion credentials
runtime-error-deletion-status = Could not read account deletion status
runtime-error-deletion-code = Enter the confirmation code from the email
runtime-error-deletion-invalid = The account deletion confirmation is invalid
runtime-error-deletion-store = Local store is unavailable
runtime-error-deletion-spill = Could not clear temporary task output. No new account deletion request was sent.
runtime-error-deletion-account-changed = The host account changed. Reopen this screen before continuing.
runtime-error-deletion-save-intent = Could not save account deletion intent
runtime-error-deletion-read-intent = Could not read account deletion intent
runtime-error-deletion-read-credentials = Could not read saved credentials
runtime-error-deletion-confirmation-save = The server confirmed account deletion, but Maple could not save that confirmation. Local history is retained pending recovery.
runtime-error-deletion-interrupted = Account deletion persistence was interrupted; local history is retained
runtime-error-deletion-pending = Account deletion has an unknown outcome. Maple has retained your local history and blocked this account. Local history will remain retained until a successful server confirmation or an authoritative server resolution is available. Signing out or a rejected retry cannot resolve an earlier lost response.
runtime-error-deletion-wrong-code = That confirmation code is wrong or has expired

## Runtime retained store completion notices
runtime-notice-unlock-previous = That was your previous unlock password. Your current password is still active.
runtime-notice-unlock-previous-pending = That was your previous unlock password. Your current password is still active. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-unlock = Maple is unlocked.
runtime-notice-unlock-pending = Maple is unlocked. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-set-store-password = Local data is now encrypted on this computer.
runtime-notice-set-store-password-pending = Local data is now encrypted on this computer. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-change-store-password = Your unlock password changed on this computer.
runtime-notice-change-store-password-pending = Your unlock password changed on this computer. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-remove-store-password = Your unlock password was removed on this computer.
runtime-notice-remove-store-password-pending = Your unlock password was removed on this computer. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-erase-local-data = Local data was erased. Choose how to set up Maple.
runtime-notice-erase-local-data-pending = Local data was erased. Choose how to set up Maple. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-start-fresh = The current local data was deleted. Choose how to set up Maple.
runtime-notice-start-fresh-pending = The current local data was deleted. Choose how to set up Maple. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-setup-store = Maple local data is ready.
runtime-notice-setup-store-pending = Maple local data is ready. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-notice-salvage-store = Readable local data was saved in a verified replacement. The original damaged store was deleted.
runtime-notice-salvage-store-pending = Readable local data was saved in a verified replacement. The original damaged store was deleted. The change is active, but backup or metadata synchronization is still pending. Keep Maple open and retry before relying on a backup.
runtime-error-host-running-tasks = Wait for running tasks to finish.
runtime-error-host-stopping = Maple is stopping. Retry the operation after reopening Maple.

## Runtime account, API keys, and billing
runtime-error-account-load-status = Could not load the account. Try again.
runtime-error-account-load-connection = Could not load the account. Check your connection and try again.
runtime-error-verification-status = Could not send the verification email. Try again.
runtime-error-verification-connection = Could not send the verification email. Check your connection and try again.
runtime-error-password-change-status = Could not change the password. Try again.
runtime-error-password-change-connection = Could not change the password. Check your connection and try again.
runtime-error-deletion-start-status = Could not start account deletion. Try again.
runtime-error-deletion-start-connection = Could not start account deletion. Check your connection and try again.
runtime-error-keys-load-status = Could not load the API keys. Try again.
runtime-error-keys-load-connection = Could not load the API keys. Check your connection and try again.
runtime-error-key-create-status = Could not create the API key. Try again.
runtime-error-key-create-connection = Could not create the API key. Check your connection and try again.
runtime-error-key-delete-status = Could not delete the API key. Try again.
runtime-error-key-delete-connection = Could not delete the API key. Check your connection and try again.
runtime-error-account-current-required = Enter your current password
runtime-error-account-current-wrong = The current password is incorrect
runtime-error-billing-balance = Could not load the latest balance. Refresh to try again.
runtime-error-billing-whole = Buy credits in whole dollars
runtime-error-billing-guest = Anonymous accounts pay with Bitcoin
runtime-error-billing-portal = Could not open the subscription portal. Try again, or use the pricing page on the web.
runtime-error-billing-checkout = Could not start checkout. Try again, or use the pricing page on the web.
runtime-error-billing-credit-checkout = Could not start the credit checkout. Try again, or use the pricing page on the web.
runtime-error-key-plan = API keys need a Pro, Max, or Team plan
runtime-error-key-exists = A key with that name already exists
runtime-error-key-name-invalid = That key name is not allowed
runtime-error-key-missing = That key no longer exists
runtime-error-key-limit = You have reached the API key limit
runtime-error-browser-portal-link = Could not open the subscription portal: unexpected link
runtime-error-browser-portal-open = Could not open the subscription portal in your browser
runtime-error-browser-checkout-link = Could not open checkout: unexpected link
runtime-error-browser-checkout-open = Could not open checkout in your browser
runtime-error-billing-timeout = billing request timed out
runtime-error-key-name-required = Give the key a name
# $count is a number of characters.
runtime-error-key-name-length = Use at most { $count } characters for the key name
# $count is a number of characters.
runtime-error-account-password-length = Use at least { $count } characters for the new password
# $amount is a whole dollar amount.
runtime-error-credit-minimum = The minimum is ${ $amount }
# $amount is a whole dollar amount.
runtime-error-credit-maximum = The maximum is ${ $amount }
runtime-error-credit-whole = Enter a whole-dollar amount

runtime-error-account-auth-rejected = Maple API authentication was rejected
runtime-error-billing-token-rejected = billing API rejected the session token

## Runtime salvage boundaries
runtime-error-salvage-boundary = Maple cannot determine an exact recovery boundary for this damage. The original data is preserved.
runtime-error-salvage-review = The recovery loss report exceeds its review limit. The original data is preserved.
runtime-error-salvage-stale = The local data changed after this recovery preview. Review a new preview.
runtime-error-salvage-cancelled = The recovery preview was cancelled or exceeded its time budget.

## Runtime sign-in attempts
runtime-error-oauth-prepare = Could not prepare browser sign-in. Try again.
runtime-error-oauth-start-github = Could not start GitHub sign in
runtime-error-oauth-start-google = Could not start Google sign in
runtime-error-oauth-start-apple = Could not start Apple sign in
runtime-error-oauth-handoff = Browser sign-in failed or expired. Start again.
runtime-error-oauth-complete-github = GitHub sign in failed
runtime-error-oauth-complete-google = Google sign in failed
runtime-error-oauth-complete-apple = Apple sign in failed
runtime-error-oauth-cancelled = Sign in was cancelled. Start again.
runtime-error-oauth-callback = This callback does not match the pending sign in. Start again.
runtime-error-oauth-browser = Could not open your browser. Check your default browser and try again.
runtime-error-oauth-url = Paste the full URL you were redirected to (it contains code and state)
runtime-error-sign-in-publication = Sign in failed. Try again.
runtime-error-account-already-signed-in = Maple is already signed in. Sign out before changing accounts.
runtime-error-account-owner-read = Could not read saved sign-in ownership. Try again.

## Native desktop operation feedback
native-project-unavailable = This computer is unavailable. Reconnect it before renaming the project.
native-project-connection-changed = The computer connection changed. Check its current project name before trying again.
native-task-unavailable = This computer is unavailable. Reconnect it before changing the task.
native-task-connection-changed = The computer connection changed. Check the task before trying again.

## Chat attachment staging
chat-staging-file-limit = Too many retained attachments. Remove some draft files before attaching more.
chat-staging-byte-limit = Retained attachments exceed 300 MiB. Remove some draft files before attaching more.
chat-staging-unsafe-directory = Attachment staging directory is unsafe
chat-staging-private-directory = Attachment staging directory is not private
chat-staging-not-file = Choose a file, not a folder
chat-staging-file-too-large = Files must be 30 MiB or smaller
chat-staging-file-grew = The file grew while it was being attached. Please attach it again.
# $error is an untranslated diagnostic.
chat-staging-prepare-failed = Could not prepare attachment staging: { $error }
# $error is an untranslated diagnostic.
chat-staging-open-failed = Could not open the attachment: { $error }
# $error is an untranslated diagnostic.
chat-subscribe-history-failed = Could not subscribe to task history: { $error }
# $error is an untranslated diagnostic.
chat-mode-change-error = Could not change the mode: { $error }
# $error is an untranslated diagnostic when reading the new task's integrations before sending fails.
chat-new-task-integrations-read-failed = Could not read the new task's integrations before sending: { $error }
# $name is an integration name; $error is an untranslated diagnostic.
chat-integration-change-error = Could not change { $name }: { $error }
# $error is an untranslated diagnostic.
chat-project-integrations-load-failed = Could not load project integrations: { $error }
chat-output-full-budget = Full output exceeds the 32 MiB view budget.
chat-output-range-invalid = Invalid output range
chat-output-range-stalled = The output range did not advance.
chat-output-invalid = Invalid full output
chat-sidebar-order-invalid = Invalid sidebar manual order
chat-sidebar-summary-failed = Could not prepare sidebar summaries
chat-sidebar-account-inactive = The sidebar account is no longer active
chat-sidebar-page-large = Sidebar page is too large
chat-sidebar-page-stalled = Sidebar summary paging did not advance
chat-sidebar-order-cancelled = Sidebar manual ordering was cancelled
chat-sidebar-order-changed = The sidebar order changed; refresh this list
chat-search-unavailable = Search is unavailable
chat-sidebar-order-save-failed = Could not save sidebar order
chat-upload-cancelled-unsent = Upload cancelled. No message was sent.
chat-upload-retained-unconfirmed = Could not confirm the retained file upload. Your draft is retained; try again when the connection recovers.
chat-upload-receipt-cancelled = The file upload was cancelled. Your draft is retained.
chat-upload-retained-pending = The retained file upload is still in progress. Your draft is retained; try again when it completes.
chat-upload-preparing = Attachment is still being prepared
# $error is an untranslated diagnostic.
chat-upload-confirm-failed = File upload could not be confirmed: { $error }. Your draft is retained; try again when the connection recovers.
chat-settings-sync-unavailable = Maple host is unavailable; settings edits remain pending
chat-settings-sync-timeout = Maple settings synchronization timed out
chat-sidebar-sync-state-changed = Maple settings state changed; sidebar order edits remain pending
chat-sidebar-sync-timeout = Maple sidebar order synchronization timed out
chat-send-failed-heading = Send failed

## Flows: typed task completion
flows-task-cancelled = The task was cancelled

## Flows: direct pricing-page browser errors
runtime-error-browser-pricing-link = Could not open pricing: unexpected link
runtime-error-browser-pricing-open = Could not open pricing in your browser
runtime-error-mcp-no-address = Enter an address first.
runtime-error-mcp-invalid-address = Sign-in needs an http:// or https:// address.
runtime-error-mcp-unreachable = Maple could not reach this address. Check it and try again.
runtime-error-mcp-no-server = Maple reached this address, but found no MCP server there.

settings-settings-connected = Connected

# Integration app catalog
settings-catalog-search = Search apps…
settings-catalog-cancel = Cancel
settings-catalog-connect = Connect
settings-catalog-popular = Popular apps
# $count is the number of apps in the directory.
settings-catalog-see-all = See all { $count } apps
settings-catalog-custom = Custom server
settings-section-apps = Apps
settings-keywords-apps = apps, directory, catalog, mcp, connect, popular
settings-catalog-add-custom = Add a custom server
settings-catalog-custom-description = Connect an MCP server of your own, by address or command.
settings-catalog-all-connected = Every app in the directory is connected.
settings-catalog-intro = New tasks can use the apps you connect. Your sign-ins stay on this computer.
settings-catalog-empty = No apps match.
settings-catalog-stop-sign-in = Stop signing in
settings-catalog-browser-sign-in = Sign in with browser
settings-catalog-server-required = Enter a server name and URL
settings-catalog-productivity = Productivity
settings-catalog-teams = Teams
settings-catalog-business = Business
settings-catalog-developer = Developer
# $name is an app name, not translated.
settings-catalog-get-app = Get { $name }
# $name is an app name, not translated.
settings-catalog-needs-app = Needs { $name }.
# $name is an app name, not translated; $version is a version number.
settings-catalog-needs-version = Needs { $name } { $version } or newer.
settings-catalog-summary-notion = Search and update your pages and databases
settings-catalog-summary-todoist = Manage your tasks and projects
settings-catalog-summary-dropbox = Find and read your files
settings-catalog-summary-airtable = Work with your bases and records
settings-catalog-summary-evernote = Search, write and organize your notes
settings-catalog-summary-miro = Read and add to your boards
settings-catalog-summary-zapier = Run your Zaps and connected apps
settings-catalog-summary-atlassian = Work with your issues and pages
settings-catalog-summary-linear = Plan and track issues and projects
settings-catalog-summary-monday = Manage your boards and work
settings-catalog-summary-clickup = Manage your tasks and docs
settings-catalog-summary-stripe = Look up customers, payments and invoices
settings-catalog-summary-paypal = Work with your invoices and payments
settings-catalog-summary-square = Work with your orders, items and customers
settings-catalog-summary-intercom = Search your conversations and contacts
settings-catalog-summary-wix = Manage your sites and business
settings-catalog-summary-wordpress = Manage your sites and posts
settings-catalog-summary-gitlab = Work with your projects, issues and merge requests
settings-catalog-summary-vercel = Check your projects and deployments
settings-catalog-summary-cloudflare = Work with your Cloudflare account
settings-catalog-summary-supabase = Manage your databases and projects
settings-catalog-summary-sentry = Look into your errors and issues
settings-catalog-summary-playwright = Browse websites, click through pages and fill in forms
settings-catalog-summary-xcode = Build and test your Xcode projects
settings-catalog-summary-vana = Use the personal data you choose to share
settings-catalog-summary-home-assistant = See and control your smart home
settings-catalog-summary-privacy = Create and manage your virtual cards
# The field in the pop-up that asks where an app is. Also its screen reader name.
settings-catalog-address = Address
# Title of that pop-up. $name is the app, such as Home Assistant.
settings-catalog-address-title = Connect { $name }
settings-catalog-address-label-vana = Local MCP endpoint
# Settings > Server and Local MCP endpoint are Vana Desktop's own words.
settings-catalog-address-help-vana = In Vana Desktop, open Settings > Server and copy the Local MCP endpoint.
settings-catalog-address-label-home-assistant = Home Assistant address
# Model Context Protocol is the integration's name in Home Assistant.
settings-catalog-address-help-home-assistant = Add the Model Context Protocol integration in Home Assistant, then check this is the address you open it at.

# ACP client setup
settings-section-acp = ACP
settings-acp-copy-path = Copy executable path
settings-acp-copy-config = Copy configuration
settings-acp-examples = ACP examples
settings-acp-command = Command
settings-acp-copy-command = Copy command
settings-acp-examples-heading = Examples
settings-acp-intro = Apps that support the Agent Client Protocol can run Maple as their agent, from editors like Zed and JetBrains IDEs to agent harnesses like Paseo and T3 Code. They use this computer's sign-in, tasks and history, and start Maple themselves, so this window doesn't need to be open.
settings-acp-command-hint = Point any ACP client at this command. It talks to the client over standard input and output.
settings-acp-folder = Maple works in the folder the client has open. The first time you use a folder, the client asks whether to trust it.
settings-acp-tools = As in this app, Maple runs tools without asking each time.
settings-acp-desktop-only = Computer use and handing work to Codex or Claude Code only work in this app.
settings-acp-troubleshoot = If a client can't start Maple, open this app and check that you're signed in.
# $name is the app display name.
settings-acp-temporary = { $name } is running from a temporary location. Move it to your Applications folder and reopen it before connecting an ACP client.
settings-acp-zed-open = Open Agent Settings, go to External Agents, click Add Agent and choose Add Custom Agent.
settings-acp-zed-config = In the file Zed opens, replace the example under agent_servers with the entry below.
# $name is the agent name shown in that editor, not translated.
settings-acp-zed-start = Start a new thread with { $name }.
settings-acp-jb-open = In the AI Chat tool window, open the … menu and choose Add Custom Agent.
settings-acp-jb-config = Add the entry below under agent_servers in the file that opens.
# $name is the agent name shown in that editor, not translated.
settings-acp-jb-select = Select { $name } in AI Chat.
settings-acp-paseo-open = Open ~/.paseo/config.json.
settings-acp-paseo-config = Add the entry below under agents.providers.
# $name is the agent name shown in that editor, not translated.
settings-acp-paseo-start = Run paseo reload, then start an agent with { $name }.
settings-acp-t3-open = Open Settings → Providers → Add provider, then choose Show more and Local ACP command.
settings-acp-t3-config = Paste the path below as the executable and add acp as its only argument.
# $name is the agent name shown in that editor, not translated.
settings-acp-t3-start = Name it { $name }, then select it in a new thread.

# Maple inference failures; raw diagnostics remain unchanged.
runtime-provider-clock = Maple could not verify the secure server connection because this device's date or time looks wrong. Check the device's date, time and time zone settings, then try again
runtime-provider-authentication = Maple authentication failed
runtime-provider-credits = Maple credits are exhausted
runtime-provider-context = The request exceeds the context window of this model
runtime-provider-rate-limit = Maple rate limit exceeded
runtime-provider-endpoint = The Maple inference endpoint was not found
runtime-provider-timeout = The Maple request timed out
runtime-provider-connect = Network error: could not connect to Maple
runtime-provider-network = Network error: the Maple request failed
runtime-provider-stream-timeout = Maple's response stream timed out
runtime-provider-stream = Network error: Maple's encrypted response stream failed
runtime-provider-attestation = Maple could not verify the secure server connection
runtime-provider-secure-connection = Maple's encrypted connection could not be recovered
runtime-provider-prepare = Maple could not prepare the encrypted request
runtime-provider-cancelled = Maple request cancelled

settings-built-in = Built into Maple
native-dismiss = Dismiss

runtime-persistence-disk-full = The disk is full. Recent changes could not be saved. Keep Maple open, free disk space, then retry saving.
runtime-persistence-save-failed = Recent changes could not be saved. Keep Maple open and retry saving before quitting.

# Connection and modal-editing notices.
chat-host-refreshing = Reconnected. Refreshing task history. Sending and switching tasks are paused.
chat-host-reconnecting-detail = Reconnecting to the Maple host. Sending and switching tasks are paused.
chat-vim-notice-1 = invalid Vim command
chat-vim-notice-2 = Vim count capped at 999999
chat-vim-notice-3 = multiplied Vim count capped at 999999
chat-vim-notice-4 = Vim motion cannot move
chat-vim-notice-5 = Vim command made no change
chat-vim-notice-6 = line is already empty
chat-vim-notice-7 = text object is unavailable
chat-vim-notice-8 = no character to change
chat-vim-notice-9 = not enough characters to replace
chat-vim-notice-10 = no line to join
chat-vim-notice-11 = insert edit was not on grapheme boundaries
chat-vim-notice-12 = insert cursor escaped its committed replacement
chat-vim-notice-13 = insert change committed without a replayable delta
chat-vim-notice-14 = no grapheme to delete
chat-vim-notice-15 = unnamed register is empty
chat-vim-notice-16 = paste made no change
chat-vim-notice-17 = Visual selection is empty
chat-vim-notice-18 = Visual paste made no change
chat-vim-notice-19 = no Vim change to repeat
chat-vim-notice-20 = Vim repeat could not apply at this position
chat-vim-notice-21 = Vim repeat exceeds the safe output limit
chat-vim-notice-22 = Vim repeat made no change

# Keep the command and PATH unchanged.
settings-integration-install-codex = Install the Codex CLI and make sure `codex` is on your PATH, then reopen this page.

# Keep the command and PATH unchanged.
settings-integration-install-claude = Install Claude Code and make sure `claude` is on PATH, then reopen this page.

# Settings → Tools: a label and a one-line description for each tool the model can be offered.
settings-tools-intro = Choose which tools the model can use in tasks on this computer. Changes apply to open tasks from their next request.
settings-tools-intro-remote = Choose which tools the model can use in tasks on the selected computer. Changes apply to its open tasks from their next request.
settings-tools-loading = Loading tools…
settings-tools-elsewhere = External agents, MCP servers and computer use are in Integrations.
settings-tools-read = Read files
settings-tools-read-description = Read text files and images.
settings-tools-shell = Terminal
settings-tools-shell-description = Run commands in the task's folder.
settings-tools-edit = Edit files
settings-tools-edit-description = Change parts of existing files.
settings-tools-write = Write files
settings-tools-write-description = Create files, or replace what they contain.
settings-tools-grep = Search file contents
settings-tools-grep-description = Search inside files for text, without running commands.
settings-tools-find = Find files
settings-tools-find-description = Find files by name, without running commands.
settings-tools-ls = List files
settings-tools-ls-description = List what a folder contains, without running commands.
settings-tools-read-image = Look at images
settings-tools-read-image-description = View images from attachments, files and links.
settings-tools-todo-write = Task plan
settings-tools-todo-write-description = Keep the task's steps above the message box while it works.
settings-tools-request-user-input = Questions for you
settings-tools-request-user-input-description = Stop to ask you short questions and wait for your answers.
settings-tools-web = Web
settings-tools-web-description = Search the web and read public pages.
settings-tools-python = Python
settings-tools-python-description = Run Python in a scratchpad that keeps its variables between calls.

# Settings → Account → Sessions & Devices
runtime-error-sessions-load-status = Could not load sessions. Try again.
runtime-error-sessions-load-connection = Could not load sessions. Check your connection and try again.
runtime-error-session-revoke-status = Could not revoke the session. Try again.
runtime-error-session-revoke-connection = Could not revoke the session. Check your connection and try again.
runtime-error-sessions-revoke-others-status = Could not sign out other devices. Try again.
runtime-error-sessions-revoke-others-connection = Could not sign out other devices. Check your connection and try again.
runtime-error-session-missing = That session no longer exists.
runtime-error-sessions-unavailable = Session management is not available on this server yet.
runtime-error-session-id-invalid = Invalid session identifier.

settings-sessions-title = Sessions & Devices
settings-sessions-refresh = Refresh
settings-sessions-refreshing = Refreshing…
settings-sessions-loading = Loading sessions…
settings-sessions-empty = No active sessions found.
settings-sessions-prerollout-note = Sessions created before durable sessions rolled out won't appear individually here, but "Sign out other devices" still signs them out immediately.
settings-sessions-auth-expired = This session is no longer active. Sign out and sign in again to continue.
settings-sessions-sign-in-again = Sign in again
settings-sessions-current-badge = Current session
settings-sessions-client-chat = Maple Research
settings-sessions-client-work = Maple Work
settings-sessions-client-proxy = Maple Proxy
settings-sessions-client-managed-host = Cloud sandbox
settings-sessions-client-unknown = Maple session
settings-sessions-category-device = Device
settings-sessions-category-managed-host = Cloud sandbox
# $date is a formatted calendar date.
settings-sessions-signed-in-on = Signed in { $date }
# $date is a formatted calendar date.
settings-sessions-last-active-on = Last active { $date }
# $date is a formatted calendar date.
settings-sessions-expires-on = Expires { $date }
# $date is a formatted calendar date.
settings-sessions-ended-on = Ended { $date }
settings-sessions-revoke = Revoke
settings-sessions-confirm-revoke = Confirm revoke
settings-sessions-revoking = Revoking…
settings-sessions-revoked-one = Session revoked.
settings-sessions-revoke-others-title = Sign out other devices
settings-sessions-revoke-others-subtitle = Sign out all other signed-in Maple apps and paired personal computers while keeping this device signed in. Cloud sandboxes keep running unless you check the box below.
settings-sessions-revoke-all-legacy-title = Sign out all devices (including this one)
settings-sessions-revoke-all-legacy-subtitle = This device is still using a session from before durable sessions rolled out and hasn't upgraded yet, so signing out will sign out all devices including this one. Cloud sandboxes keep running unless you check the box below.
settings-sessions-include-managed-hosts = Also revoke cloud sandboxes
settings-sessions-revoke-others = Sign out other devices
settings-sessions-revoke-all-legacy = Sign out all devices (including this one)
settings-sessions-confirm-revoke-others = Confirm sign out
settings-sessions-confirm-revoke-all-legacy = Confirm sign out (including this device)
settings-sessions-revoking-others = Signing out…
settings-sessions-revoked-none = No other active sessions to sign out.
# $count is the number of sessions that were signed out.
settings-sessions-revoked-others = { $count ->
    [one] Signed out { $count } other session.
   *[other] Signed out { $count } other sessions.
}
# $count is the number of recently ended or revoked sessions.
settings-sessions-ended-toggle = Recent / Ended sessions ({ $count })
settings-sessions-reason-logout = Signed out
settings-sessions-reason-revoked = Revoked
settings-sessions-reason-password-changed = Password changed
settings-sessions-reason-security-revoked = Security revoked
settings-sessions-reason-account-deleted = Account deleted
settings-sessions-reason-session-limit = Signed out (session limit)
settings-sessions-reason-expired = Expired

settings-sandbox-cloud-computers = Cloud computers
settings-sandbox-cloud-computers-subtitle = Run persistent Maple Work computers on your own cloud provider account. Provider credentials stay on this computer.
settings-sandbox-providers-heading = Cloud providers
settings-sandbox-provider-options = Provider options
settings-sandbox-refresh = Refresh list
settings-sandbox-loading = Refreshing…
settings-sandbox-generating-key = Generating setup key…
settings-sandbox-connecting = Connecting…
settings-sandbox-testing = Testing connection…
settings-sandbox-disconnecting = Disconnecting…
settings-sandbox-in-progress = Setting up
settings-sandbox-setting-up = Setting up cloud computer…
# $name is the display name of the cloud computer currently being set up.
settings-sandbox-setting-up-named = Setting up { $name }…
settings-sandbox-creating-detail = Creating VM, installing Maple Work, and pairing automatically. This usually takes about a minute.
settings-sandbox-pausing = Pausing VM to save resources…
settings-sandbox-resuming = Resuming VM and reconnecting…
settings-sandbox-restarting = Draining host and restarting VM…
settings-sandbox-upgrading = Upgrading Maple Work on this cloud computer…
settings-sandbox-reauthorizing = Authorizing Maple Work and pairing automatically…
settings-sandbox-deleting = Revoking access and deleting cloud computer…
settings-sandbox-badge-pausing = Pausing…
settings-sandbox-badge-resuming = Resuming…
settings-sandbox-badge-restarting = Restarting…
settings-sandbox-badge-upgrading = Updating…
settings-sandbox-badge-authorizing = Authorizing…
settings-sandbox-badge-deleting = Deleting…
settings-sandbox-badge-action-needed = Action needed
settings-sandbox-badge-ready = Ready
settings-sandbox-connected = Connected
settings-sandbox-tier-standard-cloud = Standard cloud
settings-sandbox-tier-confidential-tee = Confidential TEE
# $account is the verified exe.dev account label (such as email and region).
settings-sandbox-exe-connected-detail = Standard cloud · { $account }
settings-sandbox-connect-provider = Connect
settings-sandbox-new-computer = + New computer
settings-sandbox-exe-step1 = 1. Copy this public key and add it in exe.dev Security settings.
settings-sandbox-exe-step2 = 2. Once added, verify to finish connecting.
settings-sandbox-verify-connect = Verify & connect
settings-sandbox-prefer-token = Have an API token (exe1.) instead?
settings-sandbox-prefer-key = Use a setup key instead
settings-sandbox-saved-setup-key = Saved Maple setup public key
settings-sandbox-show-key = View setup key
settings-sandbox-hide-key = Hide setup key
settings-sandbox-copy-key = Copy public key
settings-sandbox-key-copied = Public key copied to clipboard.
settings-sandbox-open-exe-security = Open exe.dev Security
settings-sandbox-exe-token-help = Paste a scoped exe1. API token from exe.dev. It stays only on this computer.
settings-sandbox-exe-token-placeholder = exe1.…
settings-sandbox-enter-token = Paste an exe1. API token first.
settings-sandbox-test-connection = Test connection
settings-sandbox-connection-verified = Provider connection verified.
settings-sandbox-provider-connected = Connected to exe.dev.
settings-sandbox-disconnect = Disconnect
settings-sandbox-disconnect-warning = Disconnect exe.dev from this computer? Your existing cloud computers stay untouched on exe.dev.
settings-sandbox-confirm-disconnect = Confirm disconnect
settings-sandbox-provider-disconnected = Disconnected from exe.dev. Your existing cloud computers stay untouched.
settings-sandbox-create-title = New cloud computer
settings-sandbox-create-subtitle = Creates a private exe.dev VM, installs Maple Work, and pairs it automatically.
settings-sandbox-create-name-placeholder = Optional name (e.g. dev-box)
settings-sandbox-create-button = Create
# $name is the display name of the newly created cloud computer.
settings-sandbox-created = { $name } is ready and paired in your sidebar.
# $provider is the cloud provider name and $tier is the cloud privacy tier label.
settings-sandbox-card-meta-provider = { $provider } · { $tier }
# $provider is the cloud provider name, $region is the cloud region display name, and $tier is the cloud privacy tier label.
settings-sandbox-card-meta-provider-region = { $provider } · { $region } · { $tier }
settings-sandbox-needs-auth-detail = Choose Authorize to connect Maple Work to this computer. Your files stay intact.
# $meta is the provider, region, and tier metadata summary for a paused cloud computer.
settings-sandbox-paused-detail = { $meta } · Resume anytime to pick up where you left off.
settings-sandbox-power-running = Running
settings-sandbox-power-paused = Paused
settings-sandbox-power-provisioning = Starting…
settings-sandbox-power-locked = Waiting for unlock
settings-sandbox-power-error = Error
settings-sandbox-power-unknown = Unknown state
settings-sandbox-authorize = Authorize
settings-sandbox-reauthorize = Reauthorize
settings-sandbox-pause = Pause
settings-sandbox-resume = Resume
settings-sandbox-restart = Restart
settings-sandbox-upgrade = Upgrade Maple Work
settings-sandbox-delete = Delete
settings-sandbox-delete-warning = Permanently deletes this cloud computer and all its files on the provider.
settings-sandbox-confirm-delete = Delete permanently
settings-sandbox-paused-notice = Cloud computer paused.
settings-sandbox-resumed-notice = Cloud computer resumed and ready.
settings-sandbox-resumed-cold-notice = Cloud computer resumed (cold booted).
settings-sandbox-restarted-notice = Cloud computer restarted.
settings-sandbox-upgraded-notice = Upgraded Maple Work on this cloud computer.
settings-sandbox-reauthorized-notice = Cloud computer authorized and paired.
settings-sandbox-deleted-notice = Cloud computer deleted.
# $account is the verified Tinfoil account label (such as email or organization namespace).
settings-sandbox-tinfoil-connected-detail = Confidential TEE · { $account }
settings-sandbox-tinfoil-oauth-button = Sign in with Tinfoil
settings-sandbox-tinfoil-oauth-help = Sign in with your Tinfoil account in your browser. Personal and organization accounts are supported.
settings-sandbox-tinfoil-prefer-api-key = Use an Admin API key instead
settings-sandbox-tinfoil-prefer-oauth = Sign in with browser instead
settings-sandbox-tinfoil-api-key-help = Paste a Tinfoil Admin API key (admin_…). It stays only on this computer.
settings-sandbox-tinfoil-api-key-placeholder = admin_…
settings-sandbox-enter-tinfoil-key = Paste a Tinfoil API key first.
settings-sandbox-open-tinfoil-console = Open Tinfoil Dashboard
settings-sandbox-tinfoil-connected = Connected to Tinfoil.
settings-sandbox-tinfoil-disconnect-warning = Disconnect Tinfoil from this computer? Your existing Bunkers and workspace keys stay untouched.
settings-sandbox-tinfoil-disconnected = Disconnected from Tinfoil.
settings-sandbox-tinfoil-create-subtitle = Creates an attested confidential Tinfoil Bunker, unlocks its encrypted workspace, installs Maple Work, and pairs it automatically.
settings-sandbox-provider-picker-label = Cloud provider
settings-sandbox-start = Start
settings-sandbox-stop = Stop
settings-sandbox-unlock = Unlock
settings-sandbox-starting = Starting Bunker, verifying attestation, and unlocking workspace…
settings-sandbox-stopping = Draining host and stopping Bunker…
settings-sandbox-unlocking = Verifying hardware attestation and unlocking encrypted workspace…
settings-sandbox-badge-starting = Starting…
settings-sandbox-badge-stopping = Stopping…
settings-sandbox-badge-unlocking = Unlocking…
settings-sandbox-power-stopped = Stopped
# $meta is the provider, region, and tier metadata summary for a stopped cloud computer.
settings-sandbox-stopped-detail = { $meta } · Start anytime to unlock your encrypted workspace and reconnect.
# $meta is the provider, region, and tier metadata summary for a locked cloud computer.
settings-sandbox-locked-detail = { $meta } · Choose Unlock to attest this Bunker and open its encrypted workspace.
settings-sandbox-started-notice = Cloud computer started and unlocked.
settings-sandbox-stopped-notice = Cloud computer stopped.
settings-sandbox-unlocked-notice = Encrypted workspace verified and unlocked.
settings-sandbox-export-recovery = Export recovery…
settings-sandbox-import-recovery = Import recovery…
settings-sandbox-export-recovery-title = Export Tinfoil recovery bundle
settings-sandbox-export-recovery-help = Encrypts your owner key, Bunker workspace keys, bindings, and registry ID with a passphrase (at least 8 characters) so you can unlock your Bunkers from a replacement computer.
settings-sandbox-recovery-passphrase-placeholder = Recovery passphrase (min 8 characters)
settings-sandbox-export-copy-button = Encrypt & copy bundle
# $count is the number of Tinfoil Bunkers included in the recovery bundle.
settings-sandbox-export-recovery-copied = Encrypted recovery bundle copied to clipboard ({ $count } Bunkers). Store it safely.
settings-sandbox-import-recovery-title = Import Tinfoil recovery bundle
settings-sandbox-import-recovery-help = Paste an encrypted Maple Work recovery bundle and enter its passphrase to restore your owner key and Bunker workspace keys.
settings-sandbox-recovery-bundle-placeholder = Paste encrypted recovery JSON…
settings-sandbox-import-button = Import recovery
# $count is the number of Tinfoil Bunkers restored from the recovery bundle.
settings-sandbox-import-recovery-done = Recovery bundle imported ({ $count } Bunkers restored).
settings-sandbox-enter-recovery-passphrase = Enter a recovery passphrase (at least 8 characters).
settings-sandbox-enter-recovery-bundle = Paste an encrypted recovery bundle first.
settings-sandbox-exporting-recovery = Encrypting recovery bundle…
settings-sandbox-importing-recovery = Decrypting and restoring recovery bundle…
settings-command-line = Command line
settings-command-line-tool = Command line tool
settings-command-line-checking = Checking…
settings-command-line-install = Install
settings-command-line-installing = Installing…
settings-command-line-update = Update
settings-command-line-updating = Updating…
settings-command-line-remove = Remove
settings-command-line-removing = Removing…
# $command is the CLI command name (for example maple-agent); $dir is the folder where it will be installed.
settings-command-line-missing = Add { $command } to { $dir } so terminals and ACP clients such as Zed or Paseo can run “{ $command } acp”.
# $command is the CLI command name; $path is the installed launcher path; $dir is its parent folder.
settings-command-line-installed-off-path = Installed at { $path }, but { $dir } is not on your shell’s PATH. Add it to PATH to run { $command } from a terminal.
# $command is the CLI command name; $path is the installed launcher path.
settings-command-line-installed = { $command } runs this app from { $path }. ACP clients can start it with “{ $command } acp”.
# $path is the existing launcher path that points to another copy of Maple Work.
settings-command-line-stale = { $path } runs a different copy of Maple Work. Update it to run this one.
# $path is the existing file path that Maple Work did not create.
settings-command-line-foreign = { $path } already exists and was not created by Maple Work. Remove or rename it to install the command.
settings-command-line-unavailable-unpackaged = Available in installed builds of Maple Work. Development builds run through their own launcher.
settings-command-line-unavailable-no-home = Could not find your home folder.
settings-command-line-unavailable-locate-app = Could not locate Maple Work.
settings-command-line-unavailable-macos-location = Move Maple Work to Applications and open it from there to install the command.
settings-command-line-unavailable-flatpak = Not available in the Flatpak build.
settings-command-line-unavailable-windows = Not available on Windows yet. Run maple-agent.exe from the Maple Work install folder.
settings-command-line-unavailable-platform = Not available on this platform.
settings-command-line-unavailable-check-failed = Could not check the command.
settings-command-line-unavailable-non-utf8 = Maple Work’s install path is not valid UTF-8.
settings-command-line-error-cancelled = Cancelled; nothing was changed.
settings-command-line-error-admin-prompt = Could not ask for administrator rights.
settings-command-line-error-admin-change = Could not change /usr/local/bin with administrator rights.
settings-command-line-error-admin-unavailable = Administrator rights are not available here.
# $dir is the system directory whose ownership or permissions prevent privileged installation.
settings-command-line-error-unsafe-dir = { $dir } does not have safe root-only permissions; nothing was changed.
# $path is the file path that Maple Work did not create.
settings-command-line-error-foreign = { $path } was not created by Maple Work; nothing was changed.
# $path is the launcher path; $detail is the OS error text.
settings-command-line-error-write = Could not write { $path }: { $detail }
# $path is the launcher path; $detail is the OS error text.
settings-command-line-error-remove = Could not remove { $path }: { $detail }
settings-command-line-error-invalid-path = The command path is invalid.
settings-command-line-error-task-failed = Could not finish the command line change.

settings-billing-invite-friends = Invite friends
settings-billing-invite-friends-description = Share your invite link and track rewards on the web.
settings-billing-opened-the-invite-page-in-your-browser = Opened the invite page in your browser.
