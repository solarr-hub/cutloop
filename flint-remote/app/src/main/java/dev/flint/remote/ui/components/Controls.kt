package dev.flint.remote.ui.components

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.flint.remote.net.RemoteKey
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.hypot
import kotlin.math.min

/** Tactile feedback that respects the user's in-app setting. */
class Haptics(private val view: View, private val enabled: Boolean) {
    fun tap() {
        if (enabled) view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
    }

    fun tick() {
        if (enabled) view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
    }

    fun confirm() {
        if (!enabled) return
        val c = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) HapticFeedbackConstants.CONFIRM
        else HapticFeedbackConstants.LONG_PRESS
        view.performHapticFeedback(c)
    }
}

@Composable
fun rememberHaptics(enabled: Boolean): Haptics {
    val view = LocalView.current
    return remember(view, enabled) { Haptics(view, enabled) }
}

private const val REPEAT_DELAY_MS = 380L
private const val REPEAT_INTERVAL_MS = 110L

/**
 * A press-and-hold surface: fires once on touch down (no waiting for release, so it feels
 * instant) and, if [repeatable], keeps firing while held.
 */
fun Modifier.pressAndHold(
    repeatable: Boolean,
    onPressedChange: (Boolean) -> Unit,
    onPress: (repeat: Boolean) -> Unit,
): Modifier = pointerInput(repeatable) {
    coroutineScopeHolder { scope ->
        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false)
            down.consume()
            onPressedChange(true)
            onPress(false)
            var repeater: Job? = null
            if (repeatable) {
                repeater = scope.launch {
                    delay(REPEAT_DELAY_MS)
                    while (isActive) {
                        onPress(true)
                        delay(REPEAT_INTERVAL_MS)
                    }
                }
            }
            do {
                val event = awaitPointerEvent(PointerEventPass.Main)
                event.changes.forEach { it.consume() }
            } while (event.changes.any { it.pressed })
            repeater?.cancel()
            onPressedChange(false)
        }
    }
}

/** Gives a pointerInput block a coroutine scope tied to the gesture detector's lifetime. */
private suspend fun androidx.compose.ui.input.pointer.PointerInputScope.coroutineScopeHolder(
    block: suspend androidx.compose.ui.input.pointer.PointerInputScope.(kotlinx.coroutines.CoroutineScope) -> Unit,
) {
    kotlinx.coroutines.coroutineScope { block(this) }
}

/** Round or pill remote button with an icon and optional caption. */
@Composable
fun RemoteButton(
    icon: ImageVector,
    label: String,
    modifier: Modifier = Modifier,
    showLabel: Boolean = true,
    size: Dp = 64.dp,
    shape: Shape = CircleShape,
    emphasized: Boolean = false,
    enabled: Boolean = true,
    repeatable: Boolean = false,
    haptics: Haptics? = null,
    onPress: (repeat: Boolean) -> Unit,
) {
    var pressed by remember { mutableStateOf(false) }
    val scheme = MaterialTheme.colorScheme
    val base = if (emphasized) scheme.primary else scheme.surfaceContainerHigh
    val pressedColor = if (emphasized) scheme.primary.copy(alpha = 0.82f) else scheme.surfaceContainerHighest
    val bg by animateColorAsState(if (pressed) pressedColor else base, label = "btnBg")
    val scale by animateFloatAsState(if (pressed) 0.93f else 1f, spring(stiffness = 900f), label = "btnScale")
    val content = if (emphasized) scheme.onPrimary else scheme.onSurface
    val currentOnPress by rememberUpdatedState(onPress)
    Column(
        modifier = modifier,
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .size(size)
                .scale(scale)
                .clip(shape)
                .background(if (enabled) bg else scheme.surfaceContainer)
                .semantics {
                    role = Role.Button
                    contentDescription = label
                    onClick { currentOnPress(false); true }
                }
                .then(
                    if (enabled) {
                        Modifier.pressAndHold(
                            repeatable = repeatable,
                            onPressedChange = { pressed = it },
                            onPress = { repeat ->
                                if (repeat) haptics?.tick() else haptics?.tap()
                                currentOnPress(repeat)
                            },
                        )
                    } else {
                        Modifier
                    },
                ),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                icon,
                contentDescription = null,
                tint = if (enabled) content else scheme.onSurfaceVariant.copy(alpha = 0.4f),
                modifier = Modifier.size(size * 0.40f),
            )
        }
        if (showLabel) {
            Text(
                label,
                style = MaterialTheme.typography.labelMedium,
                color = scheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
    }
}

/**
 * The circular direction pad. Hit-testing is by angle from the centre, so the whole ring is
 * a target (not just the arrows), and the OK button sits in the middle.
 */
@Composable
fun DPad(
    modifier: Modifier = Modifier,
    haptics: Haptics,
    onPress: (RemoteKey, repeat: Boolean) -> Unit,
) {
    var pressed by remember { mutableStateOf<RemoteKey?>(null) }
    val currentOnPress by rememberUpdatedState(onPress)
    val scheme = MaterialTheme.colorScheme
    val okScale by animateFloatAsState(
        if (pressed == RemoteKey.SELECT) 0.92f else 1f,
        spring(stiffness = 900f),
        label = "okScale",
    )
    val ringColor = scheme.surfaceContainerHigh
    val ringEdge = scheme.outlineVariant
    val glow = scheme.primary
    val inner = 0.38f

    BoxWithConstraints(
        modifier = modifier
            .aspectRatio(1f)
            .semantics { contentDescription = "Direction pad" }
            .pointerInput(Unit) {
                coroutineScopeHolder { scope ->
                    awaitEachGesture {
                        val down = awaitFirstDown()
                        val key = zoneFor(down.position, Size(size.width.toFloat(), size.height.toFloat()), inner)
                            ?: return@awaitEachGesture
                        down.consume()
                        pressed = key
                        haptics.tap()
                        currentOnPress(key, false)
                        val repeater = if (key.isNavigation) {
                            scope.launch {
                                delay(REPEAT_DELAY_MS)
                                while (isActive) {
                                    haptics.tick()
                                    currentOnPress(key, true)
                                    delay(REPEAT_INTERVAL_MS)
                                }
                            }
                        } else {
                            null
                        }
                        do {
                            val event = awaitPointerEvent()
                            event.changes.forEach { it.consume() }
                        } while (event.changes.any { it.pressed })
                        repeater?.cancel()
                        pressed = null
                    }
                }
            },
    ) {
        val dim = min(maxWidth.value, maxHeight.value).dp
        Canvas(Modifier.fillMaxSize()) {
            val r = size.minDimension / 2f
            val c = Offset(size.width / 2f, size.height / 2f)
            drawCircle(
                brush = Brush.radialGradient(
                    listOf(ringColor, ringColor.copy(alpha = 0.92f)),
                    center = c,
                    radius = r,
                ),
                radius = r,
                center = c,
            )
            drawCircle(ringEdge, radius = r - 0.5.dp.toPx(), center = c, style = Stroke(1.dp.toPx()))
            pressed?.takeIf { it.isNavigation }?.let { key ->
                val start = when (key) {
                    RemoteKey.RIGHT -> -45f
                    RemoteKey.DOWN -> 45f
                    RemoteKey.LEFT -> 135f
                    else -> 225f
                }
                drawArc(
                    brush = Brush.radialGradient(
                        listOf(glow.copy(alpha = 0.0f), glow.copy(alpha = 0.28f)),
                        center = c,
                        radius = r,
                    ),
                    startAngle = start,
                    sweepAngle = 90f,
                    useCenter = true,
                    topLeft = Offset(c.x - r, c.y - r),
                    size = Size(r * 2, r * 2),
                )
            }
        }
        val arrowTint = scheme.onSurfaceVariant
        val pressedTint = scheme.primary
        val arrowSize = dim * 0.13f
        val pad = dim * 0.06f
        fun tint(k: RemoteKey) = if (pressed == k) pressedTint else arrowTint
        Icon(Icons.Rounded.KeyboardArrowUp, null, tint = tint(RemoteKey.UP),
            modifier = Modifier.align(Alignment.TopCenter).padding(top = pad).size(arrowSize))
        Icon(Icons.Rounded.KeyboardArrowDown, null, tint = tint(RemoteKey.DOWN),
            modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = pad).size(arrowSize))
        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowLeft, null, tint = tint(RemoteKey.LEFT),
            modifier = Modifier.align(Alignment.CenterStart).padding(start = pad).size(arrowSize))
        Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, null, tint = tint(RemoteKey.RIGHT),
            modifier = Modifier.align(Alignment.CenterEnd).padding(end = pad).size(arrowSize))

        Box(
            modifier = Modifier
                .align(Alignment.Center)
                .size(dim * inner)
                .scale(okScale)
                .clip(CircleShape)
                .background(
                    Brush.verticalGradient(
                        listOf(
                            lerpColor(scheme.primary, Color.White, 0.12f),
                            lerpColor(scheme.primary, Color.Black, 0.10f),
                        ),
                    ),
                )
                .border(1.dp, Color.White.copy(alpha = 0.10f), CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                "OK",
                color = scheme.onPrimary,
                fontWeight = FontWeight.Bold,
                fontSize = (dim.value * 0.065f).sp,
                letterSpacing = 1.sp,
            )
        }
    }
}

private fun lerpColor(a: Color, b: Color, t: Float) = Color(
    red = a.red + (b.red - a.red) * t,
    green = a.green + (b.green - a.green) * t,
    blue = a.blue + (b.blue - a.blue) * t,
    alpha = a.alpha,
)

/** Which part of the pad a touch at [p] lands on, or null outside the ring. */
internal fun zoneFor(p: Offset, size: Size, innerFraction: Float): RemoteKey? {
    val cx = size.width / 2f
    val cy = size.height / 2f
    val dx = p.x - cx
    val dy = p.y - cy
    val r = min(cx, cy)
    val dist = hypot(dx, dy)
    if (dist > r * 1.04f) return null
    if (dist < r * innerFraction) return RemoteKey.SELECT
    val angle = Math.toDegrees(atan2(dy, dx).toDouble())
    return when {
        angle >= -45 && angle < 45 -> RemoteKey.RIGHT
        angle >= 45 && angle < 135 -> RemoteKey.DOWN
        angle >= -135 && angle < -45 -> RemoteKey.UP
        else -> RemoteKey.LEFT
    }
}

/**
 * Trackpad-style control: swipe to move (one arrow per [stepDp] travelled), tap for OK, and
 * rest your finger after a swipe to keep scrolling in that direction.
 */
@Composable
fun TouchPad(
    modifier: Modifier = Modifier,
    stepDp: Int,
    haptics: Haptics,
    onPress: (RemoteKey, repeat: Boolean) -> Unit,
) {
    val scheme = MaterialTheme.colorScheme
    var touch by remember { mutableStateOf<Offset?>(null) }
    val currentOnPress by rememberUpdatedState(onPress)
    val glow = scheme.primary
    val dotColor = scheme.outlineVariant

    Box(
        modifier = modifier
            .fillMaxWidth()
            .aspectRatio(1f)
            .clip(RoundedCornerShape(36.dp))
            .background(scheme.surfaceContainerHigh)
            .border(1.dp, scheme.outlineVariant, RoundedCornerShape(36.dp))
            .semantics { contentDescription = "Touchpad. Swipe to move, tap to select." }
            .pointerInput(stepDp) {
                val stepPx = stepDp.dp.toPx()
                val slop = viewConfiguration.touchSlop
                awaitEachGesture {
                    val down = awaitFirstDown()
                    touch = down.position
                    val startTime = down.uptimeMillis
                    var acc = Offset.Zero
                    var travelled = 0f
                    var lastDir: RemoteKey? = null
                    var lastStepAt = startTime
                    var now = startTime
                    var restingSince = startTime
                    while (true) {
                        val event = withTimeoutOrNull(60) { awaitPointerEvent() }
                        if (event == null) {
                            now += 60
                            // Finger resting after a swipe: keep going that way.
                            val dir = lastDir
                            if (dir != null && now - restingSince > 450 && now - lastStepAt >= 130) {
                                haptics.tick()
                                currentOnPress(dir, true)
                                lastStepAt = now
                            }
                            continue
                        }
                        val change = event.changes.firstOrNull() ?: break
                        now = change.uptimeMillis
                        if (!change.pressed) break
                        val delta = change.positionChange()
                        change.consume()
                        touch = change.position
                        if (delta.getDistance() > 0.5f) restingSince = now
                        acc += delta
                        travelled += delta.getDistance()
                        while (abs(acc.x) >= stepPx || abs(acc.y) >= stepPx) {
                            val horizontal = abs(acc.x) >= abs(acc.y)
                            val dir = if (horizontal) {
                                if (acc.x > 0) RemoteKey.RIGHT else RemoteKey.LEFT
                            } else {
                                if (acc.y > 0) RemoteKey.DOWN else RemoteKey.UP
                            }
                            haptics.tick()
                            currentOnPress(dir, false)
                            lastDir = dir
                            lastStepAt = now
                            acc = if (horizontal) {
                                Offset(acc.x - stepPx * kotlin.math.sign(acc.x), 0f)
                            } else {
                                Offset(0f, acc.y - stepPx * kotlin.math.sign(acc.y))
                            }
                        }
                    }
                    if (travelled < slop && now - startTime < 450) {
                        haptics.tap()
                        currentOnPress(RemoteKey.SELECT, false)
                    }
                    touch = null
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.fillMaxSize()) {
            val gap = 22.dp.toPx()
            var y = gap
            while (y < size.height) {
                var x = gap
                while (x < size.width) {
                    drawCircle(dotColor, radius = 1.2.dp.toPx(), center = Offset(x, y))
                    x += gap
                }
                y += gap
            }
            touch?.let { p ->
                drawCircle(
                    Brush.radialGradient(listOf(glow.copy(alpha = 0.35f), glow.copy(alpha = 0f)), center = p, radius = 70.dp.toPx()),
                    radius = 70.dp.toPx(),
                    center = p,
                )
            }
        }
        if (touch == null) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Swipe to move", style = MaterialTheme.typography.titleMedium, color = scheme.onSurfaceVariant)
                Box(Modifier.height(4.dp))
                Text(
                    "Tap to select · rest to keep scrolling",
                    style = MaterialTheme.typography.bodySmall,
                    color = scheme.onSurfaceVariant.copy(alpha = 0.7f),
                )
            }
        }
    }
}
