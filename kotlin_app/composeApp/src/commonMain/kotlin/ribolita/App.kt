package ribolita

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import ribolita.ffi.AppException
import ribolita.ffi.AppListener
import ribolita.ffi.AppView
import ribolita.ffi.Input
import ribolita.ffi.RibolitaApp

/** Holds the view Rust last gave us, and fetches it again whenever it changes. */
class AppModel private constructor() : AppListener {
    private lateinit var app: RibolitaApp
    private val main = CoroutineScope(Dispatchers.Main)
    val name: String get() = app.programName()
    var view by mutableStateOf<AppView?>(null)
        private set

    /** Called from Rust's threads. */
    override fun changed() {
        main.launch { refresh() }
    }

    fun refresh() {
        view = app.view()
    }

    fun input(id: String, input: Input) {
        app.input(id, input)
        refresh()
    }

    /** null when it went, what went wrong otherwise. */
    fun connect(peer: String, token: String): String? =
        try {
            app.connect(peer, token)
            null
        } catch (e: AppException) {
            e.message
        }

    companion object {
        /** Opens the program's data under `dataDir`, or where the platform keeps such things. */
        fun open(dataDir: String?): AppModel {
            val model = AppModel()
            model.app = RibolitaApp.open(dataDir, model)
            model.refresh()
            return model
        }
    }
}

/** The whole app, or what kept it from opening. */
@Composable
fun App(model: Result<AppModel>) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) {
        Surface(Modifier.fillMaxSize()) {
            model.fold(
                onSuccess = { AppScreen(it) },
                onFailure = {
                    Text("Couldn't open the program: ${it.message}", Modifier.safeDrawingPadding().padding(16.dp))
                },
            )
        }
    }
}

@Composable
fun AppScreen(model: AppModel) {
    val view = model.view ?: return
    Column(
        Modifier.fillMaxSize().safeDrawingPadding().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        UiContent(view.ui, model::input)
        if (view.status.isNotEmpty()) {
            Text(view.status, style = MaterialTheme.typography.bodySmall)
        }
        HorizontalDivider()
        SyncPanel(model)
    }
}

@Composable
fun SyncPanel(model: AppModel) {
    val sync = model.view?.sync ?: return
    var open by remember { mutableStateOf(false) }
    var peer by remember { mutableStateOf("") }
    var token by remember { mutableStateOf("") }
    var problem by remember { mutableStateOf<String?>(null) }

    TextButton(onClick = { open = !open }) {
        Text((if (open) "▾ " else "▸ ") + "Sync", style = MaterialTheme.typography.titleMedium)
    }
    if (!open) return
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SelectionContainer {
            Text("This device: ${sync.nodeId}", style = MaterialTheme.typography.bodySmall)
        }
        Text(
            if (sync.peers.isEmpty()) "No peers connected" else "Connected to ${sync.peers.joinToString(", ")}",
            style = MaterialTheme.typography.bodySmall,
        )
        OutlinedTextField(peer, { peer = it }, Modifier.fillMaxWidth(), label = { Text("Peer") }, singleLine = true)
        OutlinedTextField(
            token,
            { token = it },
            Modifier.fillMaxWidth(),
            label = { Text("API key (servers only)") },
            singleLine = true,
        )
        problem?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
        Button(onClick = {
            problem = model.connect(peer, token)
            if (problem == null) peer = ""
        }) { Text("Connect") }
    }
}
