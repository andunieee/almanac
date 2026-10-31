package ribolita

import androidx.compose.ui.window.Window
import androidx.compose.ui.window.application
import kotlin.system.exitProcess

fun main() {
    val model = runCatching { AppModel.open(System.getenv("DATA_DIR")) }
    application {
        Window(
            // Rust's threads (sync, refreshes) would keep the process alive
            onCloseRequest = { exitProcess(0) },
            title = model.map { it.name }.getOrDefault("Ribolita"),
        ) {
            App(model)
        }
    }
}
