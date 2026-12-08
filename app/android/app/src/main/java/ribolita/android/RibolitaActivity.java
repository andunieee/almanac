package ribolita.android;

import android.Manifest;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Color;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;

import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;

import com.google.android.gms.common.moduleinstall.InstallStatusListener;
import com.google.android.gms.common.moduleinstall.ModuleInstall;
import com.google.android.gms.common.moduleinstall.ModuleInstallClient;
import com.google.android.gms.common.moduleinstall.ModuleInstallRequest;
import com.google.android.gms.common.moduleinstall.ModuleInstallStatusUpdate;
import com.google.mlkit.vision.barcode.common.Barcode;
import com.google.mlkit.vision.codescanner.GmsBarcodeScanner;
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions;
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The app's activity. The UI and everything it does are native code (libribolita_app, started by
 * NativeActivity in `android_main`); this does what it can't do from there: the window insets,
 * the multicast lock for mDNS, Bluetooth's permissions, picking files, scanning codes and the
 * clipboard. Rust asks through {@link #request} and gets its answer through {@link Native#result}.
 */
public class RibolitaActivity extends NativeActivity {
    static final int REQ_BLUETOOTH = 1;
    static final int REQ_PICK = 2;

    static final String[] BLUETOOTH_PERMISSIONS = {
        Manifest.permission.BLUETOOTH_SCAN,
        Manifest.permission.BLUETOOTH_CONNECT,
        Manifest.permission.BLUETOOTH_ADVERTISE,
    };

    static {
        // NativeActivity opens the same library (android.app.lib_name) for android_main; loading
        // it here first lets the JVM find Native's methods.
        System.loadLibrary("ribolita_app");
    }

    /** The requests waiting on the user, by kind. */
    private long bluetoothRequest;
    private long pickRequest;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        // mDNS needs multicast, which Android filters out unless asked
        WifiManager wifi = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        WifiManager.MulticastLock lock = wifi.createMulticastLock("ribolita-mdns");
        lock.setReferenceCounted(false);
        lock.acquire();
        edgeToEdge();
    }

    /**
     * NativeActivity gives the UI the whole window, under the system bars: their size (and the
     * keyboard's) goes to Rust, which keeps the content clear of them. The surface needs focus for
     * key events to arrive.
     */
    @SuppressWarnings("deprecation")
    private void edgeToEdge() {
        WindowCompat.setDecorFitsSystemWindows(getWindow(), false);
        if (Build.VERSION.SDK_INT < 35) {
            getWindow().setStatusBarColor(Color.TRANSPARENT);
            getWindow().setNavigationBarColor(Color.TRANSPARENT);
        }
        if (Build.VERSION.SDK_INT >= 29) {
            getWindow().setStatusBarContrastEnforced(false);
            getWindow().setNavigationBarContrastEnforced(false);
        }
        View decor = getWindow().getDecorView();
        ViewCompat.setOnApplyWindowInsetsListener(decor, (v, insets) -> {
            float density = getResources().getDisplayMetrics().density;
            androidx.core.graphics.Insets bars = insets.getInsets(
                    WindowInsetsCompat.Type.systemBars() | WindowInsetsCompat.Type.displayCutout());
            int ime = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom;
            Native.insets(bars.left / density, bars.top / density, bars.right / density,
                    Math.max(bars.bottom, ime) / density);
            return insets;
        });
        decor.post(() -> {
            View surface = findSurface(decor);
            if (surface != null) {
                surface.setFocusable(true);
                surface.setFocusableInTouchMode(true);
                surface.requestFocus();
            }
        });
    }

    private static View findSurface(View view) {
        if (view instanceof SurfaceView) return view;
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                View found = findSurface(group.getChildAt(i));
                if (found != null) return found;
            }
        }
        return null;
    }

    /** Called from Rust, on its thread. `id` 0 wants no answer. */
    public void request(String op, long id, byte[] data) {
        runOnUiThread(() -> {
            try {
                handle(op, id, data);
            } catch (Exception e) {
                fail(id, e.toString());
            }
        });
    }

    private void handle(String op, long id, byte[] data) throws Exception {
        switch (op) {
            case "bluetooth": {
                // blew's Android side needs API 33
                if (Build.VERSION.SDK_INT < 33) {
                    reply(id, new byte[]{0});
                    break;
                }
                List<String> missing = new ArrayList<>();
                for (String permission : BLUETOOTH_PERMISSIONS) {
                    if (checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) {
                        missing.add(permission);
                    }
                }
                if (missing.isEmpty()) {
                    reply(id, new byte[]{1});
                } else {
                    bluetoothRequest = id;
                    requestPermissions(missing.toArray(new String[0]), REQ_BLUETOOTH);
                }
                break;
            }
            case "pick_program": {
                pickRequest = id;
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType("*/*");
                intent.putExtra(Intent.EXTRA_MIME_TYPES,
                        new String[]{"application/wasm", "application/octet-stream", "*/*"});
                startActivityForResult(intent, REQ_PICK);
                break;
            }
            case "scan":
                scan(id);
                break;
            case "copy": {
                ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                clipboard.setPrimaryClip(ClipData.newPlainText("Ribolita", new String(data, StandardCharsets.UTF_8)));
                reply(id, new byte[0]);
                break;
            }
            case "move_to_back":
                moveTaskToBack(true);
                reply(id, new byte[0]);
                break;
            default:
                fail(id, "Unknown request " + op);
        }
    }

    /**
     * Scans a QR code with Google Play services' scanner. Its UI is a module Play services
     * downloads when an app needs it, which installing from the Play Store asks for (see the
     * manifest), but installing otherwise doesn't: it's installed here first if it's missing.
     */
    private void scan(long id) {
        GmsBarcodeScannerOptions options = new GmsBarcodeScannerOptions.Builder()
                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                .build();
        GmsBarcodeScanner scanner = GmsBarcodeScanning.getClient(this, options);
        Runnable start = () -> scanner.startScan()
                .addOnSuccessListener(code -> {
                    String text = code.getRawValue();
                    if (text != null) {
                        reply(id, text.getBytes(StandardCharsets.UTF_8));
                    } else {
                        fail(id, "The code holds no text.");
                    }
                })
                .addOnCanceledListener(() -> fail(id, "cancelled"))
                .addOnFailureListener(e -> fail(id, e.toString()));
        ModuleInstallClient installer = ModuleInstall.getClient(this);
        InstallStatusListener listener = new InstallStatusListener() {
            @Override
            public void onInstallStatusUpdated(ModuleInstallStatusUpdate update) {
                int state = update.getInstallState();
                if (state == ModuleInstallStatusUpdate.InstallState.STATE_COMPLETED) {
                    installer.unregisterListener(this);
                    runOnUiThread(start);
                } else if (state == ModuleInstallStatusUpdate.InstallState.STATE_FAILED
                        || state == ModuleInstallStatusUpdate.InstallState.STATE_CANCELED) {
                    installer.unregisterListener(this);
                    fail(id, "Google Play services couldn't install its code scanner.");
                }
            }
        };
        ModuleInstallRequest request = ModuleInstallRequest.newBuilder()
                .addApi(scanner)
                .setListener(listener)
                .build();
        installer.installModules(request)
                .addOnSuccessListener(response -> {
                    if (response.areModulesAlreadyInstalled()) {
                        installer.unregisterListener(listener);
                        start.run();
                    }
                })
                .addOnFailureListener(e -> fail(id, "Couldn't get the code scanner: " + e));
    }

    private static void reply(long id, byte[] data) {
        if (id != 0) Native.result(id, data, null);
    }

    private static void fail(long id, String message) {
        if (id != 0) Native.result(id, null, message);
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode != REQ_BLUETOOTH || bluetoothRequest == 0) return;
        boolean granted = grantResults.length > 0;
        for (int result : grantResults) {
            granted &= result == PackageManager.PERMISSION_GRANTED;
        }
        reply(bluetoothRequest, new byte[]{(byte) (granted ? 1 : 0)});
        bluetoothRequest = 0;
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent intent) {
        super.onActivityResult(requestCode, resultCode, intent);
        if (requestCode != REQ_PICK || pickRequest == 0) return;
        long id = pickRequest;
        pickRequest = 0;
        Uri uri = intent == null ? null : intent.getData();
        if (resultCode != RESULT_OK || uri == null) {
            fail(id, "cancelled");
            return;
        }
        try {
            reply(id, readPicked(uri));
        } catch (Exception e) {
            fail(id, e.toString());
        }
    }

    /** A picked file as Rust wants it: its name's length (4 bytes), its name, its contents. */
    private byte[] readPicked(Uri uri) throws Exception {
        String name = "program";
        try (Cursor cursor = getContentResolver().query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && cursor.getString(0) != null) {
                name = cursor.getString(0);
            }
        }
        ByteArrayOutputStream contents = new ByteArrayOutputStream();
        try (InputStream in = getContentResolver().openInputStream(uri)) {
            byte[] buffer = new byte[64 * 1024];
            for (int n; (n = in.read(buffer)) > 0; ) {
                contents.write(buffer, 0, n);
            }
        }
        byte[] nameBytes = name.getBytes(StandardCharsets.UTF_8);
        return ByteBuffer.allocate(4 + nameBytes.length + contents.size())
                .putInt(nameBytes.length)
                .put(nameBytes)
                .put(contents.toByteArray())
                .array();
    }

    /**
     * The UI's event loop can't be started again in this process (winit allows one per process),
     * and NativeActivity waits here for it to end, which it never does. So the activity's end is
     * the process's (the manifest handles every configuration change, so that's only when the user
     * or the system closes it); the next launch starts afresh.
     */
    @Override
    protected void onDestroy() {
        android.os.Process.killProcess(android.os.Process.myPid());
        super.onDestroy();
    }
}
