package cloud.opensecret.maple.work

import androidx.compose.material3.*
import androidx.compose.runtime.*
import uniffi.maple_work_mobile.*

@Composable
internal fun WorkPanel(state: WorkState, panel: Panel) {
    val work = LocalWork.current
    WorkSheet(s("Choose model"), { work.dispatch(state, Intent.DismissPanel) }) {
        if (panel is Panel.Models) panel.choices.forEach { model ->
            RowAction(modelName(model), enabled = !state.busy) { work.dispatch(state, Intent.PickModel(model)) }
        }
    }
}
