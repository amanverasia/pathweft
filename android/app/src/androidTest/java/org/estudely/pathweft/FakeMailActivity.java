package org.estudely.pathweft;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * A stand-in mail app in the test package: it only says that it opened, and whether address and extras agree.
 * In Java, because it runs in the test package's own process, which has no Kotlin library.
 */
public class FakeMailActivity extends Activity {
    static final String OPENED = "Test mail app opened";
    static final String SAME = "The address and the extras say the same";

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        // Half of the screen each, so that no bar at the top hides one of them.
        for (String line : new String[] {OPENED, same(getIntent()) ? SAME : "The address and the extras differ"}) {
            TextView view = new TextView(this);
            view.setText(line);
            column.addView(view, new LinearLayout.LayoutParams(-1, 0, 1f));
        }
        setContentView(column);
    }

    private static boolean same(Intent intent) {
        String address = String.valueOf(intent.getDataString());
        String subject = null;
        String body = null;
        for (String part : address.substring(address.indexOf('?') + 1).split("&")) {
            int cut = part.indexOf('=');
            if (cut < 0) continue;
            String value = Uri.decode(part.substring(cut + 1));
            if (part.startsWith("subject=")) subject = value;
            if (part.startsWith("body=")) body = value;
        }
        return body != null && !body.isEmpty() && body.replace("\r\n", "\n").equals(intent.getStringExtra(Intent.EXTRA_TEXT))
            && subject != null && subject.equals(intent.getStringExtra(Intent.EXTRA_SUBJECT));
    }
}
