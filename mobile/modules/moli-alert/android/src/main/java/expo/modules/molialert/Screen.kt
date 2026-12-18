package expo.modules.molialert

import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/** `main`: the one in Moli's yellow. */
internal class ScreenButton(val label: String, val main: Boolean, val onClick: () -> Unit)

/** A title, a message, buttons, in Moli's colours (app.json): dark ground,
 *  warm yellow. */
internal fun messageScreen(context: Context, title: String, text: String, buttons: List<ScreenButton>): View {
  fun dp(v: Float) = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, v, context.resources.displayMetrics).toInt()
  return LinearLayout(context).apply {
    orientation = LinearLayout.VERTICAL
    gravity = Gravity.CENTER
    setBackgroundColor(Color.parseColor("#161512"))
    setPadding(dp(28f), dp(48f), dp(28f), dp(48f))
    addView(TextView(context).apply {
      this.text = title
      setTextColor(Color.parseColor("#E8B931"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 30f)
      typeface = Typeface.DEFAULT_BOLD
      gravity = Gravity.CENTER
    })
    addView(TextView(context).apply {
      this.text = text
      setTextColor(Color.parseColor("#F2EEE6"))
      setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
      gravity = Gravity.CENTER
      setPadding(0, dp(16f), 0, dp(40f))
    })
    for (button in buttons) {
      addView(Button(context).apply {
        this.text = button.label
        isAllCaps = false
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
        setTextColor(Color.parseColor(if (button.main) "#1D1A15" else "#F2EEE6"))
        background = GradientDrawable().apply {
          cornerRadius = dp(28f).toFloat()
          setColor(Color.parseColor(if (button.main) "#E8B931" else "#2A2823"))
        }
        layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(56f)).apply {
          topMargin = dp(12f)
        }
        setOnClickListener { button.onClick() }
      })
    }
  }
}
