package cloud.opensecret.maple.work

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import kotlinx.coroutines.delay
import uniffi.maple_work_mobile.*

@Composable
internal fun ComputerFeaturesView(state: WorkState, info: ComputerFeatures) {
    val work = LocalWork.current
    state.selected?.let { Text(it.displayName() + " · " + it.suffix, style = label) }
    @Composable fun switches(items: List<ComputerSwitch>) {
        for (item in items) {
            val hint = when (item.availability) {
                SwitchAvailability.SETUP -> s("Finish setup on the computer")
                SwitchAvailability.MISSING -> s("Not detected on this computer")
                SwitchAvailability.UNAVAILABLE -> s("Unavailable on this computer")
                SwitchAvailability.READY -> item.byDefault?.takeIf { it != item.enabled }?.let {
                    s(if (it) "On by default" else "Off by default")
                }
            }
            ToggleRow(item.label(), item.enabled, hint,
                enabled = !state.busy && (item.enabled || item.availability == SwitchAvailability.READY)) { enabled ->
                work.dispatch(state, Intent.Features(FeatureAction.Toggle(item.kind, item.id, enabled)))
            }
        }
    }
    SectionLabel(s("Integrations"))
    if (info.integrations == null) Caption(s("Integrations are unavailable on this computer."))
    else info.integrations?.let { if (it.isEmpty()) Caption(s("No integrations reported.")) else switches(it) }
    Caption(s("Set up providers and grant system permissions on the computer. Enable agents here, then choose them in Task details. Computer use is a default for new tasks."))
    SectionLabel(s("Tools"))
    if (info.tools == null) Caption(s("Update Maple Work on this computer to manage its tools."))
    else info.tools?.let { switches(it) }
    Caption(s("These switches apply to your tasks on this computer. Each task keeps its own permission mode."))
    RowAction(s("Refresh"), Icons.Outlined.Refresh, enabled = !state.busy) {
        work.dispatch(state, Intent.Features(FeatureAction.Read))
    }
}

@Composable
private fun ComputerSwitch.label() = if (kind == SwitchKind.INTEGRATION) when (id) {
    "maple" -> s("Maple subagents")
    "cua-driver" -> s("Computer use")
    else -> name
} else when (id) {
    "shell" -> s("Shell")
    "read" -> s("Read files")
    "write" -> s("Write files")
    "edit" -> s("Edit files")
    "grep" -> s("Search file contents")
    "find" -> s("Find files")
    "ls" -> s("List folders")
    "read_image" -> s("Read images")
    "web" -> s("Web search and open links")
    "todo_write" -> s("Manage to-do lists")
    "request_user_input" -> s("Ask questions")
    "python" -> s("Python")
    else -> name
}

@Composable
internal fun ComputerUpdates(state: WorkState, info: UpdateInfo) {
    val work = LocalWork.current
    val host = state.selected ?: return
    var proposed by remember(host.endpoint, info.confirmation) { mutableStateOf(false) }
    var inspected by remember(host.endpoint, info.acknowledge) { mutableStateOf(false) }
    val current by rememberUpdatedState(state)
    fun send(action: UpdateAction) { work.dispatch(state, Intent.Maintenance(action)) }
    LaunchedEffect(info.watch, host.endpoint) {
        // Poll the existing status once. A feed check or installation
        // always needs a separate tap, even during reconnect.
        if (info.watch) {
            delay(5_000)
            val view = current
            if (!view.busy && view.selected?.endpoint == host.endpoint && view.panel is Panel.Maintenance) {
                work.dispatch(view, Intent.Maintenance(UpdateAction.Status))
            }
        }
    }
    SectionLabel(host.displayName())
    InfoBlock {
        Detail("Maple Work", info.version)
        info.build?.let { Detail(s("Build"), it) }
        Detail(s("Platform"), info.platform)
        Detail(s("Source"), info.source.take(12))
        Detail(s("This phone"), info.controller)
    }
    if (info.version != "unknown" && info.version != info.controller && info.offered != info.controller) {
        Caption(s("The computer and this phone run different versions of Maple Work."))
    }
    SectionLabel(s("Reported status"))
    InfoBlock {
        Text(s(if (info.stale && state.busy) "Contacting computer…" else info.state.message()), style = label)
        info.offered?.let { Detail(s("Offered version"), it) }
        info.offeredBuild?.let { Detail(s("Build"), it) }
        info.offeredSource?.let { Detail(s("Source"), it.take(12)) }
        if (info.stale && !state.busy) Caption(s("This is an earlier status. Check again before updating."))
        val outcome = info.outcome
        val block = info.blocked
        if (outcome != null && !info.stale) {
            info.requested?.let { Detail(s("Requested version"), it) }
            Text(s(outcome.message()))
            if (info.acknowledge != null) TextButton({ inspected = true }, enabled = !state.busy) {
                Text(s("I checked this computer"))
            }
        } else if (block != null && info.confirmation == null) Caption(s(block.message()))
        else if (!info.canUpdate) Caption(s("Update locally on this computer. This version cannot install updates remotely."))
    }
    val token = info.confirmation
    val version = info.offered
    if (token != null && version != null && !info.stale) {
        Primary(s("Update to %@…", version), enabled = !state.unresolved && !state.busy) { proposed = true }
        if (proposed && !state.unresolved && !state.busy) Confirm(s("Update the remote computer?"),
            s("Updating %@ to %@ (build %@) stops work and remote access. This phone will stay on %@. Different versions may affect compatibility with your computers. This feature is experimental. Continue only if you can reach the computer directly for repair.",
                host.displayName(), version, info.offeredBuild.orEmpty(), info.controller),
            s("Update and restart"), { proposed = false }, true) {
            proposed = false
            send(UpdateAction.Install(token, true))
        }
    }
    val acknowledgement = info.acknowledge
    if (inspected && acknowledgement != null && !info.stale && !state.busy) Confirm(s("Clear the unconfirmed result?"),
        s("Only clear this after verifying on the computer that installation has finished or never started. Clearing cannot stop an update."),
        s("Clear result"), { inspected = false }, true) {
        inspected = false
        send(UpdateAction.Acknowledge(acknowledgement, true))
    }
    RowAction(s("Check again"), Icons.Outlined.Refresh, enabled = !state.busy) { send(UpdateAction.Status) }
    Caption(s("Check again reads the computer’s last status. After a restart, reconnect and return here to check the result."))
    if (info.canCheck) {
        RowAction(s("Check for updates"), Icons.Outlined.SystemUpdateAlt, enabled = !state.busy) { send(UpdateAction.Check) }
        Caption(s("Ask the computer to check for a new release. Its automatic download settings still apply. Installation requires separate confirmation."))
    } else Caption(s("Check for new releases directly on this computer."))
}

private fun HostUpdateState.message() = when (this) {
    HostUpdateState.DISABLED -> "Updates disabled"
    HostUpdateState.IDLE -> "No recent check"
    HostUpdateState.CHECKING -> "Checking for updates…"
    HostUpdateState.CURRENT -> "Up to date"
    HostUpdateState.AVAILABLE -> "Update available"
    HostUpdateState.DOWNLOADING -> "Downloading…"
    HostUpdateState.READY -> "Ready to install"
    HostUpdateState.INSTALLING -> "Installing…"
    HostUpdateState.RESTART_REQUIRED -> "Restart required"
    HostUpdateState.ERROR -> "Update check failed"
    HostUpdateState.UNKNOWN -> "Status unavailable"
}

private fun UpdateBlock.message() = when (this) {
    UpdateBlock.PASSWORD -> "Password-protected computers must be updated locally."
    UpdateBlock.UNSUPPORTED -> "This installation doesn’t support remote updates."
    UpdateBlock.DISABLED -> "Updates are disabled on this computer."
    UpdateBlock.NOT_READY -> "The update isn’t ready yet."
    UpdateBlock.BUSY -> "The computer is busy. Check again later."
    UpdateBlock.DESKTOP -> "Open Maple Work on this computer to manage updates."
    UpdateBlock.COORDINATOR -> "The computer’s updater is unavailable."
    UpdateBlock.PAIRING -> "Confirm pairing again on this computer."
    UpdateBlock.OTHER -> "Check the updater on this computer."
}

private fun InstallOutcome.message() = when (this) {
    InstallOutcome.ACCEPTED -> "The computer accepted the request. Waiting for the result."
    InstallOutcome.INSTALLING -> "The computer is installing the update."
    InstallOutcome.SUCCEEDED -> "The computer confirmed this update succeeded."
    InstallOutcome.FAILED -> "The computer reported this update failed."
    InstallOutcome.UNCONFIRMED -> "We couldn’t confirm this request. Check again or inspect the computer directly before trying another update."
    InstallOutcome.REFUSED -> "The computer declined the request. Check again before trying another update."
    InstallOutcome.NEEDS_DOWNLOAD -> "Download this update on the computer first."
    InstallOutcome.OFFER_CHANGED -> "The update changed. Check again to review the current offer."
    InstallOutcome.STORAGE_UNAVAILABLE -> "Unlock this phone to check for pending update requests."
}
