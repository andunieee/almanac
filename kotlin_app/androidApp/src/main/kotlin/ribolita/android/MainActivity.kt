package ribolita.android

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import ribolita.App
import ribolita.AppModel

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        val model = model ?: runCatching { AppModel.open(filesDir.path) }.also { model = it }
        setContent { App(model) }
    }

    companion object {
        /**
         * Opened once per process: the database and the sync node outlive the activity, which
         * is recreated on every rotation.
         */
        private var model: Result<AppModel>? = null
    }
}
