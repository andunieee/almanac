package ribolita

import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsNodeInteractionsProvider
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.v2.runComposeUiTest
import kotlin.io.path.createTempDirectory
import kotlin.test.Test

/**
 * The UI with the counter built into the library (`just build-kotlin counter`), through the
 * real bindings: what it draws comes from Rust, and taps and typing go back to it.
 */
@OptIn(ExperimentalTestApi::class)
class CounterTest {
    private fun SemanticsNodeInteractionsProvider.shows(text: String) =
        onAllNodes(hasText(text)).fetchSemanticsNodes().isNotEmpty()

    @Test
    fun countsThroughRust() = runComposeUiTest {
        val model = AppModel.open(createTempDirectory("ribolita-ui-test").toString())
        if (model.name != "Counter") {
            println("skipped: the library has ${model.name} in it, not the counter")
            return@runComposeUiTest
        }
        setContent { MaterialTheme { AppScreen(model) } }

        onNodeWithText("Count: 0").assertExists()
        // the program adds an entry, and redraws for it a moment later
        onNodeWithText("+ 1").performClick()
        waitUntil(timeoutMillis = 3_000) { shows("Count: 1") }

        onNode(hasSetTextAction() and hasText("Amount")).performTextReplacement("5")
        onNodeWithText("+ 5").performClick()
        waitUntil(timeoutMillis = 3_000) { shows("Count: 6") }

        // a local patch, without the program
        onNodeWithText("Reset amount").performClick()
        onNodeWithText("+ 1").assertExists()

        // what the program rejects comes back to it
        onNode(hasSetTextAction() and hasText("Amount")).performTextReplacement("2.5")
        onNodeWithText("+ 2.5").performClick()
        waitUntil(timeoutMillis = 3_000) { shows("Couldn't change the counter: amount must be an integer") }

        // the sync panel: Rust checks what's entered
        onNodeWithText("▸ Sync").performClick()
        onNodeWithText("This device:", substring = true).assertExists()
        onNodeWithText("Connect").performClick()
        onNodeWithText("Which peer? Enter its node id.").assertExists()
    }
}
