package ribolita

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.PrimaryTabRow
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Tab
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import ribolita.ffi.Input
import ribolita.ffi.UiView
import ribolita.ffi.Widget

/** Reports what the user did with the element `id`. */
typealias OnInput = (id: String, input: Input) -> Unit

/**
 * Draws the program's hypereffect elements. Rust has resolved them already; this only draws them
 * with the platform's own widgets, picking how each variant looks.
 */
@Composable
fun UiContent(view: UiView, onInput: OnInput) {
    Column(verticalArrangement = Arrangement.spacedBy(gap("medium"))) { Children(view, view.root, onInput) }
}

@Composable
private fun Children(view: UiView, ids: List<String>, onInput: OnInput) {
    for (child in ids) {
        key(child) { Element(view, child, onInput) }
    }
}

private fun gap(name: String): Dp = when (name) {
    "none" -> 0.dp
    "small" -> 4.dp
    "large" -> 16.dp
    else -> 8.dp
}

/** The element `id`, or nothing while it's hidden or hasn't arrived. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Element(view: UiView, id: String, onInput: OnInput) {
    val w = view.elements[id] ?: return
    val children: @Composable (List<String>) -> Unit = { Children(view, it, onInput) }
    when (w) {
        is Widget.Column -> Column(
            Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(gap(w.gap)),
            horizontalAlignment = when (w.align) {
                "center" -> Alignment.CenterHorizontally
                "end" -> Alignment.End
                else -> Alignment.Start
            },
        ) { children(w.children) }

        is Widget.Row -> {
            val horizontal = when (w.justify) {
                "center" -> Arrangement.spacedBy(gap(w.gap), Alignment.CenterHorizontally)
                "end" -> Arrangement.spacedBy(gap(w.gap), Alignment.End)
                "between" -> Arrangement.SpaceBetween
                else -> Arrangement.spacedBy(gap(w.gap), Alignment.Start)
            }
            val vertical = when (w.align) {
                "start" -> Alignment.Top
                "end" -> Alignment.Bottom
                else -> Alignment.CenterVertically
            }
            if (w.wrap) {
                FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = horizontal) { children(w.children) }
            } else {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = horizontal, verticalAlignment = vertical) {
                    children(w.children)
                }
            }
        }

        is Widget.Card -> Card(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(gap(w.gap))) {
                w.title?.let { Text(it, Modifier.semantics { heading() }, style = MaterialTheme.typography.titleMedium) }
                children(w.children)
            }
        }

        is Widget.ItemList -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (w.children.isEmpty()) {
                w.empty?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
            }
            children(w.children)
        }

        is Widget.Tabs -> Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            val selected = w.tabs.indexOfFirst { it.id == w.selected }.coerceAtLeast(0)
            PrimaryTabRow(selectedTabIndex = selected) {
                w.tabs.forEachIndexed { i, tab ->
                    Tab(
                        selected = i == selected,
                        onClick = { onInput(id, Input.Tab(tab.id)) },
                        text = { Text(tab.label) },
                    )
                }
            }
            if (w.selected.isNotEmpty()) Element(view, w.selected, onInput)
        }

        is Widget.Tab -> Column(verticalArrangement = Arrangement.spacedBy(gap(w.gap))) { children(w.children) }

        is Widget.Dialog -> if (w.open) {
            Dialog(onDismissRequest = { if (w.dismissable) onInput(id, Input.Dismiss) }) {
                Card {
                    Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        w.title?.let { Text(it, style = MaterialTheme.typography.headlineSmall) }
                        children(w.children)
                    }
                }
            }
        }

        is Widget.Text -> {
            val t = MaterialTheme.typography
            val heading = w.variant in setOf("h1", "h2", "h3")
            Text(
                w.text,
                if (heading) Modifier.semantics { heading() } else Modifier,
                style = when (w.variant) {
                    "h1" -> t.headlineMedium
                    "h2" -> t.headlineSmall
                    "h3" -> t.titleMedium
                    "caption" -> t.bodySmall
                    "code" -> t.bodyMedium.merge(TextStyle(fontFamily = FontFamily.Monospace))
                    else -> t.bodyLarge
                },
            )
        }

        is Widget.Notice -> {
            val (container, content) = tone(w.variant)
            Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors(containerColor = container, contentColor = content)) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    w.title?.let { Text(it, style = MaterialTheme.typography.titleSmall) }
                    Text(w.text, style = MaterialTheme.typography.bodyMedium)
                }
            }
        }

        is Widget.Badge -> {
            val (container, content) = tone(w.variant)
            Surface(color = container, contentColor = content, shape = MaterialTheme.shapes.small) {
                Text(w.text, Modifier.padding(horizontal = 8.dp, vertical = 2.dp), style = MaterialTheme.typography.labelMedium)
            }
        }

        // drawing images needs a loader; until then, say what's there
        is Widget.Image -> Text("[${w.alt.ifEmpty { "image" }}]", style = MaterialTheme.typography.bodySmall)

        is Widget.Divider -> HorizontalDivider()

        is Widget.Progress -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            w.label?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
            val value = w.value?.toFloat()?.coerceIn(0f, 1f)
            when {
                w.variant == "spinner" && value == null -> CircularProgressIndicator()
                w.variant == "spinner" -> CircularProgressIndicator(progress = { value!! })
                value == null -> LinearProgressIndicator(Modifier.fillMaxWidth())
                else -> LinearProgressIndicator(progress = { value }, Modifier.fillMaxWidth())
            }
        }

        is Widget.Button -> {
            val press = { onInput(id, Input.Press) }
            val content: @Composable () -> Unit = { Text(w.label) }
            val c = MaterialTheme.colorScheme
            when (w.variant) {
                "primary" -> Button(press, enabled = w.enabled) { content() }
                "plain" -> TextButton(press, enabled = w.enabled) { content() }
                "success" -> Button(
                    press,
                    enabled = w.enabled,
                    colors = ButtonDefaults.buttonColors(containerColor = c.tertiary, contentColor = c.onTertiary),
                ) { content() }
                "failure" -> Button(
                    press,
                    enabled = w.enabled,
                    colors = ButtonDefaults.buttonColors(containerColor = c.error, contentColor = c.onError),
                ) { content() }
                else -> OutlinedButton(press, enabled = w.enabled) { content() }
            }
        }

        is Widget.Input -> {
            var focused by remember { mutableStateOf(false) }
            val multiline = w.variant == "multiline"
            OutlinedTextField(
                value = w.value,
                onValueChange = { onInput(id, Input.Text(it)) },
                modifier = Modifier.fillMaxWidth().onFocusChanged {
                    // done editing
                    if (focused && !it.isFocused) onInput(id, Input.Commit)
                    focused = it.isFocused
                },
                enabled = w.enabled,
                label = w.label?.let { { Text(it) } },
                placeholder = w.placeholder?.let { { Text(it) } },
                isError = w.error.isNotEmpty(),
                supportingText = if (w.error.isNotEmpty()) ({ Text(w.error) }) else null,
                visualTransformation = if (w.variant == "password") PasswordVisualTransformation() else VisualTransformation.None,
                keyboardOptions = KeyboardOptions(
                    keyboardType = when (w.variant) {
                        "number" -> KeyboardType.Decimal
                        "email" -> KeyboardType.Email
                        "password" -> KeyboardType.Password
                        else -> KeyboardType.Text
                    },
                    imeAction = if (multiline) ImeAction.Default else ImeAction.Done,
                ),
                keyboardActions = KeyboardActions(onDone = { onInput(id, Input.Submit) }),
                singleLine = !multiline,
                minLines = if (multiline) 3 else 1,
            )
        }

        is Widget.Checkbox -> Row(
            Modifier.toggleable(
                w.checked,
                enabled = w.enabled,
                role = if (w.variant == "switch") Role.Switch else Role.Checkbox,
            ) { onInput(id, Input.Checked(it)) },
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (w.variant == "switch") {
                Switch(w.checked, onCheckedChange = null, enabled = w.enabled)
            } else {
                Checkbox(w.checked, onCheckedChange = null, enabled = w.enabled)
            }
            Text(w.label)
        }

        is Widget.Select -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            w.label?.let { Text(it, style = MaterialTheme.typography.labelLarge) }
            val select = { value: String -> onInput(id, Input.Select(value)) }
            when (w.variant) {
                "radio" -> for (option in w.options) {
                    Row(
                        Modifier.fillMaxWidth().selectable(
                            option.value == w.selected,
                            enabled = w.enabled,
                            role = Role.RadioButton,
                        ) { select(option.value) },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        RadioButton(option.value == w.selected, onClick = null, enabled = w.enabled)
                        Text(option.label, Modifier.padding(start = 8.dp))
                    }
                }

                "segmented" -> SingleChoiceSegmentedButtonRow {
                    w.options.forEachIndexed { i, option ->
                        SegmentedButton(
                            selected = option.value == w.selected,
                            onClick = { select(option.value) },
                            shape = SegmentedButtonDefaults.itemShape(i, w.options.size),
                            enabled = w.enabled,
                        ) { Text(option.label) }
                    }
                }

                else -> {
                    var open by remember { mutableStateOf(false) }
                    val current = w.options.firstOrNull { it.value == w.selected }?.label ?: "Choose…"
                    OutlinedButton(onClick = { open = true }, enabled = w.enabled) { Text("$current ▾") }
                    DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                        for (option in w.options) {
                            DropdownMenuItem(
                                text = { Text(option.label) },
                                onClick = {
                                    open = false
                                    select(option.value)
                                },
                            )
                        }
                    }
                }
            }
        }

        is Widget.Slider -> Column {
            w.label?.let { Text(it, style = MaterialTheme.typography.labelLarge) }
            val span = w.max - w.min
            val steps = if (w.step > 0 && span / w.step <= 100) (span / w.step).toInt() - 1 else 0
            Slider(
                value = w.value.toFloat(),
                onValueChange = { onInput(id, Input.Slide(it.toDouble())) },
                enabled = w.enabled,
                valueRange = w.min.toFloat()..w.max.toFloat(),
                steps = steps.coerceAtLeast(0),
            )
        }
    }
}

/** Container and content colours for a semantic variant. */
@Composable
private fun tone(variant: String): Pair<Color, Color> {
    val c = MaterialTheme.colorScheme
    return when (variant) {
        "success" -> c.tertiaryContainer to c.onTertiaryContainer
        "warning" -> c.secondaryContainer to c.onSecondaryContainer
        "failure" -> c.errorContainer to c.onErrorContainer
        "neutral" -> c.surfaceVariant to c.onSurfaceVariant
        else -> c.primaryContainer to c.onPrimaryContainer
    }
}
