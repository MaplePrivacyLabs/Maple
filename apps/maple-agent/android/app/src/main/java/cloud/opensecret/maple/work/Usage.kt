package cloud.opensecret.maple.work

import android.content.ActivityNotFoundException
import android.net.Uri
import androidx.activity.compose.LocalActivity
import androidx.browser.customtabs.CustomTabsIntent
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.OpenInNew
import androidx.compose.material.icons.outlined.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import java.text.NumberFormat
import java.time.*
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Locale
import uniffi.maple_work_mobile.*

private fun day(value: String, locale: Locale) = runCatching {
    LocalDate.parse(value).format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(locale))
}.getOrDefault(value)

private class Amounts(locale: Locale) {
    private val credits = NumberFormat.getNumberInstance(locale).apply { maximumFractionDigits = 4 }
    private val numbers = NumberFormat.getIntegerInstance(locale)
    private val percent = NumberFormat.getPercentInstance(locale)
    fun credits(value: Double) = credits.format(value)
    fun count(value: ULong) = numbers.format(value.toString().toBigInteger())
    fun count(value: Long) = numbers.format(value)
    fun percent(value: UByte) = percent.format(value.toDouble() / 100)
}

@Composable
internal fun UsageSettings(service: AccountServices) {
    val locale = workLocale
    val amounts = remember(locale) { Amounts(locale) }
    val zone = remember { ZoneId.systemDefault() }
    val months = remember(zone) { (0..12).map { YearMonth.now(zone).minusMonths(it.toLong()) } }
    var period by remember { mutableStateOf("") }
    var retry by remember { mutableIntStateOf(0) }
    var loading by remember { mutableStateOf(true) }
    var usage by remember { mutableStateOf<UsageScreen?>(null) }
    LaunchedEffect(period, retry) {
        loading = true
        val month = period.takeIf { it.isNotEmpty() }
        usage = onWorker { service.usage(month, zone.id) }
        loading = false
    }
    val refresh = { retry++; Unit }
    SectionLabel(s("Plan"))
    val plan = usage?.plan
    if (plan != null) PlanDetails(plan, amounts, service)
    else if (!loading) RetryBlock(s("Couldn’t load your plan."), refresh)
    SectionLabel(s("Activity"))
    val pattern = DateTimeFormatter.ofPattern("LLLL yyyy", locale)
    ValueMenu(s("Period"), Icons.Outlined.DateRange, period,
        listOf("" to s("Last 30 days")) + months.mapIndexed { index, month ->
            month.toString() to if (index == 0) s("This month") else month.format(pattern)
        }) { period = it }
    val report = usage?.report
    when {
        loading -> SmallSpinner()
        report == null -> RetryBlock(s("Couldn’t load usage for this period."), refresh)
        else -> key(period) {
            Caption(day(report.start, locale) + " – " + day(report.end, locale) + " · " + zone.id)
            InfoBlock {
                Totals(report.total, amounts)
                HorizontalDivider(color = ink.border)
                Detail(s("Plan credits used"), amounts.credits(report.included))
                Detail(s("Extra credits used"), amounts.credits(report.extra))
            }
            if (report.days.isEmpty()) Caption(s("No activity in this period."))
            else {
                DailyUsage(report, amounts)
                if (report.models.isNotEmpty()) SectionLabel(s("By model"))
                report.models.forEach { group ->
                    UsageDetails(group.label.ifBlank { s("Unknown model") }, group.total, amounts)
                }
                if (report.apps.isNotEmpty()) SectionLabel(s("By app"))
                report.apps.forEach { group ->
                    val name = when (group.key) {
                        "chat" -> "Maple Chat"
                        "work" -> "Maple Work"
                        "proxy" -> "Maple Proxy"
                        "api" -> s("API keys")
                        else -> group.label
                    }
                    UsageDetails(name, group.total, amounts)
                }
            }
            TextButton(refresh) { Text(s("Refresh")) }
        }
    }
}

@Composable
private fun PlanDetails(plan: PlanSummary, amounts: Amounts, service: AccountServices) {
    val status = when (plan.status) {
        "active" -> s("Active")
        "trialing" -> s("Trial")
        "canceled", "cancelled" -> s("Canceled")
        "past_due" -> s("Past due")
        "unpaid" -> s("Unpaid")
        "paused" -> s("Paused")
        "incomplete" -> s("Incomplete")
        null -> s(if (plan.subscribed) "Subscribed" else "No subscription")
        else -> plan.status.orEmpty()
    }
    InfoBlock {
        Detail(s("Subscription"), listOfNotNull(plan.plan, status).joinToString(" · "))
        plan.percent?.let {
            Detail(s("Allowance used"), amounts.percent(it))
            LinearProgressIndicator(progress = { it.toFloat().coerceAtMost(100f) / 100f },
                modifier = Modifier.fillMaxWidth(), color = ink.accent, trackColor = ink.border)
        }
        val limit = plan.limit
        val used = plan.used
        if (limit != null && used != null) Caption(s("%@ of %@ credits", amounts.count(used), amounts.count(limit)))
        else plan.chatsRemaining?.takeIf { it >= 0 }?.let { Detail(s("Chats remaining"), amounts.count(it)) }
        plan.extraCredits?.let { Detail(s("Extra credits"), amounts.count(it)) }
        plan.reset?.let { reset ->
            val stamp = runCatching { Instant.parse(reset).epochSecond }.getOrNull()
            if (stamp != null) Detail(s("Resets"), dateLabel(stamp, workLocale))
        }
        plan.periodEnd?.let { Detail(s("Period ends"), dateLabel(it, workLocale)) }
        plan.provider?.let { provider ->
            Detail(s("Billed through"), when (provider) {
                "stripe" -> "Stripe"
                "zaprite" -> "Zaprite"
                "subscription_pass" -> s("Subscription pass")
                else -> provider
            })
        }
    }
    if (plan.portal) BillingPortal(service)
}

@Composable
private fun BillingPortal(service: AccountServices) {
    val scope = rememberCoroutineScope()
    val activity = LocalActivity.current
    var opening by remember { mutableStateOf(false) }
    var confirm by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    RowAction(s(if (opening) "Opening billing…" else "Manage billing"), Icons.AutoMirrored.Outlined.OpenInNew,
        enabled = !opening && activity != null) { confirm = true }
    if (failed) Caption(s("Couldn’t open the billing portal. Try again."))
    if (confirm) Confirm(s("Manage billing"), s("Open your Stripe billing portal in the browser?"),
        s("Open billing portal"), { confirm = false }) {
        confirm = false
        opening = true
        failed = false
        scope.launch {
            try {
                val uri = onWorker { service.billingPortal(true) }?.let(Uri::parse)
                if (uri?.scheme == "https" && uri.authority == "billing.stripe.com" && activity != null) {
                    CustomTabsIntent.Builder().build().launchUrl(activity, uri)
                } else failed = true
            } catch (_: ActivityNotFoundException) {
                failed = true
            } catch (_: SecurityException) {
                failed = true
            } finally { opening = false }
        }
    }
}

@Composable
private fun Totals(total: UsageTotal, amounts: Amounts) {
    Detail(s("Requests"), amounts.count(total.requests))
    Detail(s("Credits"), amounts.credits(total.credits))
    Detail(s("Uncached input tokens"), amounts.count(total.input))
    Detail(s("Cached input tokens"), if (total.cachedReported) amounts.count(total.cached) else s("Not reported"))
    Detail(s("Output tokens"), amounts.count(total.output))
}

@Composable
private fun UsageDetails(name: String, total: UsageTotal, amounts: Amounts) {
    var expanded by remember(name) { mutableStateOf(false) }
    RowAction(name, caption = amounts.credits(total.credits) + " · " + s("Credits"),
        end = { Icon(if (expanded) Icons.Outlined.ExpandLess else Icons.Outlined.ExpandMore, null) }) { expanded = !expanded }
    if (expanded) InfoBlock { Totals(total, amounts) }
}

private enum class Measure(val title: String) {
    REQUESTS("Requests"), CREDITS("Credits"), TOKENS("Tokens");
    fun value(total: UsageTotal) = when (this) {
        REQUESTS -> total.requests.toDouble()
        CREDITS -> total.credits
        TOKENS -> total.input.toDouble() + total.cached.toDouble() + total.output.toDouble()
    }
}

@Composable
private fun DailyUsage(report: UsageReport, amounts: Amounts) {
    val days = remember(report) {
        val ordered = report.days.associate { it.key to it.total }
        val first = runCatching { LocalDate.parse(report.start) }.getOrNull()
        val last = runCatching { LocalDate.parse(report.end) }.getOrNull()
        if (first == null || last == null || last < first || last > first.plusDays(31)) ordered.entries.map { it.key to it.value }
        else (0..last.toEpochDay() - first.toEpochDay()).map { index ->
            val id = first.plusDays(index).toString()
            id to ordered[id]
        }
    }
    var measure by remember { mutableStateOf(Measure.REQUESTS) }
    var chosen by remember(days) { mutableIntStateOf(days.indexOfLast { it.second != null }.coerceAtLeast(0)) }
    val values = remember(days, measure) { days.map { it.second?.let(measure::value) ?: 0.0 } }
    val peak = values.maxOrNull()?.coerceAtLeast(.000001) ?: return
    SectionLabel(s("Daily usage"))
    ValueMenu(s("Measure"), Icons.Outlined.BarChart, measure, Measure.entries.map { it to s(it.title) }) { measure = it }
    InfoBlock {
        Row(Modifier.fillMaxWidth().height(130.dp).testTag("usage-graph")
            .pointerInput(days) {
                detectTapGestures { chosen = (it.x * days.size / size.width).toInt().coerceIn(days.indices) }
            }.pointerInput(days) {
                detectDragGestures { change, _ ->
                    chosen = (change.position.x * days.size / size.width).toInt().coerceIn(days.indices)
                }
            }, verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(2.dp)) {
            values.forEachIndexed { index, number ->
                val fraction = (number / peak).toFloat().coerceIn(.018f, 1f)
                Box(Modifier.weight(1f).fillMaxHeight(fraction).background(
                    if (index == chosen) ink.accent else if (number > 0) Maple.copy(alpha = .68f) else ink.border,
                    RoundedCornerShape(4.dp)))
            }
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            ToolButton(Icons.Outlined.ChevronLeft, s("Previous day"), enabled = chosen > 0) { chosen-- }
            Text(day(days[chosen].first, workLocale), Modifier.weight(1f), style = label,
                textAlign = androidx.compose.ui.text.style.TextAlign.Center)
            ToolButton(Icons.Outlined.ChevronRight, s("Next day"), enabled = chosen < days.lastIndex) { chosen++ }
        }
        days[chosen].second?.let { Totals(it, amounts) } ?: Caption(s("No activity"))
    }
}
