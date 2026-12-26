package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import uniffi.maple_work_mobile.*

internal fun Issue.message(): String = when (this) {
    Issue.Configuration -> "This build is misconfigured. Install the latest build and try again."
    Issue.Required -> "Enter your email and password."
    Issue.Credentials -> "Check your email and password and try again."
    Issue.NewPassword -> "Use a password with 8 to 64 characters."
    Issue.PasswordMismatch -> "The passwords don’t match."
    Issue.Registration -> "Couldn’t create this account. Check your email address or try signing in."
    Issue.Browser -> "Browser sign-in didn’t finish. Try again."
    Issue.Unavailable -> "Couldn’t reach Maple. Try again."
    Issue.RateLimited -> "Too many attempts. Wait a minute and try again."
    Issue.Identity -> "Couldn’t verify this account. Sign in again."
    Issue.LocalSignOut -> "Signed out here. The server couldn’t confirm sign-out."
    Issue.Expired -> "Your session expired. Sign in again."
    Issue.VerifyEmail -> "Verify your email to connect a computer."
    Issue.Plan -> "Remote access requires a paid Maple plan."
    Issue.EligibilityUnavailable -> "Maple couldn’t check your plan. Try again in a moment."
    Issue.InvalidListing -> "Couldn’t verify the computer list."
    Issue.Locked -> "Unlock this phone and try again."
    Issue.Storage -> "Couldn’t access secure storage on this phone."
    Issue.ClearFailed -> "Couldn’t remove your account. Unlock this phone and retry sign-out."
    Issue.SaveFailed -> "Couldn’t save the session. Sign in again."
    is Issue.Remote -> v1.message()
}

internal fun Problem.message(): String = when (this) {
    Problem.OFFLINE -> "Lost contact with this computer. Check that Maple Work is running."
    Problem.REVOKED -> "This pairing is no longer valid. Forget the computer here and pair again."
    Problem.INCOMPATIBLE -> "Update Maple Work on this computer to use these controls."
    Problem.INVALID -> "Couldn’t read the response from this computer."
    Problem.NEED_WINDOW -> "Create a pairing code on the computer and enter it before it expires."
    Problem.INVALID_CODE -> "Check the eight characters in the pairing code."
    Problem.FRESH_CODE -> "Create a new code on the computer and try again."
    Problem.PENDING -> "Choose Finish pairing to confirm the connection."
    Problem.CHANGED -> "The task changed. Review it again."
    Problem.REFUSED -> "The computer declined this action."
    Problem.NO_MODEL -> "No compatible model is available on this computer."
    Problem.PENDING_SEND -> "Check the original delivery before sending another message."
    Problem.CANNOT_SEND -> "Answer any open questions before sending a message."
    Problem.FOLDERS_UNSUPPORTED -> "Update Maple Work on this computer to browse or create projects."
    Problem.COMMAND_FILES -> "Remove attachments before using a slash command."
    Problem.COMPACT_FAILED -> "Couldn’t confirm compaction. The task may be too short or still working."
    Problem.FILES_UNSUPPORTED -> "Update Maple Work on the computer to open project files."
    Problem.UNSUPPORTED_COMMAND -> "This command isn’t available here. Check Commands or open the task on desktop."
}

internal fun Notice.message(): String? = when (this) {
    Notice.SENT, Notice.QUEUED, Notice.STEERED, Notice.REMOVED, Notice.ANSWERED, Notice.UPDATED -> null
    Notice.PENDING -> "Delivery is uncertain."
    Notice.CHANGED -> "The task changed. Review it again."
    Notice.DEFAULT_UNAVAILABLE -> "Task created. Couldn’t confirm the new default model."
    Notice.NOT_SENT -> "Message wasn’t sent."
    Notice.INTERRUPTED -> "Delivery was interrupted. Check the conversation before sending again."
    Notice.REFUSED -> "The computer declined this action."
    Notice.CANCELLED -> "Stop requested."
    Notice.REQUEST_CLOSED -> "Request closed on another device."
}

internal fun Access.message(): String = when (this) {
    Access.READ_ONLY -> "Read only"
    Access.AUTO -> "Auto"
    Access.FULL_ACCESS -> "Full access"
}

@Composable
internal fun Status(state: WorkState) {
    val work = LocalWork.current
    state.issue?.let {
        Text(s(it.message()), style = MaterialTheme.typography.bodyMedium, color = ink.accent,
            modifier = Modifier.padding(vertical = 6.dp))
    }
    if (state.preferencesUnsaved) Caption(s("Changes to drafts and preferences couldn’t be saved on this phone."))
    if (state.unresolved) {
        Text(s("Delivery is uncertain. Check the original message before sending again."), style = small)
        OutlinedButton({ work.dispatch(state, Intent.CheckDelivery) }, enabled = !state.busy) {
            Text(s("Check delivery"))
        }
    } else if (state.issue == null && (state.notice != Notice.CANCELLED || state.chat?.run != null)) {
        state.notice?.message()?.let { Caption(s(it), Modifier.padding(vertical = 3.dp)) }
    }
}
