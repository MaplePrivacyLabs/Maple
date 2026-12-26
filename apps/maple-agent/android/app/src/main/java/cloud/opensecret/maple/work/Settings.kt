package cloud.opensecret.maple.work

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ExitToApp
import androidx.compose.material3.*
import androidx.compose.runtime.*
import uniffi.maple_work_mobile.*

@Composable
internal fun Settings(state: WorkState, close: () -> Unit) {
    val work = LocalWork.current
    WorkSheet(s("Settings"), close) {
        state.account?.email?.let { Caption(it) }
        LanguageMenu()
        RowAction(s("Sign out"), Icons.AutoMirrored.Outlined.ExitToApp, enabled = !state.busy, danger = true) {
            work.dispatch(state, Intent.SignOut)
        }
    }
}
