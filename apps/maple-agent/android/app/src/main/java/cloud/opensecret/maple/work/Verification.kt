package cloud.opensecret.maple.work

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import uniffi.maple_work_mobile.*

internal fun AccountResult.warning(): String? = when (this) {
    AccountResult.DONE -> null
    AccountResult.INVALID -> "Check the details and try again."
    AccountResult.CURRENT_PASSWORD -> "Check your current password."
    AccountResult.VERIFY -> "Sign in again to continue."
    AccountResult.CHANGED -> "Account details changed. Refresh and try again."
    AccountResult.RATE_LIMITED -> "Too many requests. Try again later."
    AccountResult.UNAVAILABLE -> "Couldn’t reach Maple. Try again."
    AccountResult.UNCONFIRMED -> "Maple couldn’t confirm this change. Check your account before trying again."
}

@Composable
internal fun VerifyEmail(service: AccountServices, busy: Boolean, verified: () -> Unit) {
    var code by remember { mutableStateOf("") }
    var sending by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val onSuccess by rememberUpdatedState(verified)
    fun submit(resend: Boolean) {
        if (sending || busy || (!resend && code.isBlank())) return
        val value = code.trim()
        code = ""
        message = null
        sending = true
        scope.launch {
            try {
                val result = onWorker { if (resend) service.sendVerification() else service.verifyEmail(value) }
                message = result.warning()
                if (result == AccountResult.DONE) {
                    if (resend) message = "Check your email for a new code." else onSuccess()
                }
            } finally { sending = false }
        }
    }
    Surface(color = ink.surface, shape = RoundedCornerShape(18.dp)) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(s("Verify email"), style = MaterialTheme.typography.titleMedium, color = ink.heading)
            WorkField(code, { code = it }, s("Verification code"), Modifier.testTag("verify-code"),
                enabled = !busy && !sending, secret = true, submit = { submit(false) })
            Primary(s("Verify email"), enabled = !busy && code.isNotBlank(), busy = sending) { submit(false) }
            TextButton({ submit(true) }, enabled = !busy && !sending) { Text(s("Send a new code")) }
            message?.let { Caption(s(it)) }
        }
    }
}
