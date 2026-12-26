package almanac.android;

import android.Manifest;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Color;
import android.media.MediaRecorder;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.speech.RecognitionListener;
import android.speech.RecognizerIntent;
import android.speech.SpeechRecognizer;
import android.util.Size;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewGroup;

import androidx.annotation.NonNull;
import androidx.camera.core.CameraSelector;
import androidx.camera.core.ImageAnalysis;
import androidx.camera.core.ImageProxy;
import androidx.camera.core.resolutionselector.ResolutionSelector;
import androidx.camera.core.resolutionselector.ResolutionStrategy;
import androidx.camera.lifecycle.ProcessCameraProvider;
import androidx.core.content.ContextCompat;
import androidx.core.content.FileProvider;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;
import androidx.lifecycle.Lifecycle;
import androidx.lifecycle.LifecycleOwner;
import androidx.lifecycle.LifecycleRegistry;

import com.google.common.util.concurrent.ListenableFuture;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * The app's activity. The UI and everything it does are native code (libalmanac_app, started by
 * NativeActivity in `android_main`); this does what it can't do from there: the window insets,
 * the multicast lock for mDNS, the device's name, whether a VPN is on, Bluetooth's permissions,
 * picking files, the camera, the microphone, speech recognition and the clipboard. Rust asks through {@link #request} and gets its
 * answer through {@link Native#result}, or a code for what went wrong, which Rust says in the
 * user's language; camera frames go to {@link Native#cameraFrame}.
 */
public class AlmanacActivity extends NativeActivity {
    static final int REQ_BLUETOOTH = 1;
    static final int REQ_PICK = 2;
    static final int REQ_CAMERA = 3;
    static final int REQ_MICROPHONE = 4;

    static final String[] BLUETOOTH_PERMISSIONS = {
        Manifest.permission.BLUETOOTH_SCAN,
        Manifest.permission.BLUETOOTH_CONNECT,
        Manifest.permission.BLUETOOTH_ADVERTISE,
    };

    static {
        // NativeActivity opens the same library (android.app.lib_name) for android_main; loading
        // it here first lets the JVM find Native's methods.
        System.loadLibrary("almanac_app");
    }

    /** The requests waiting on the user, by kind. */
    private long bluetoothRequest;
    private long pickRequest;
    private long listenRequest;
    private long recordRequest;

    /** The system's speech recognizer, while it listens for {@link #listenRequest}. */
    private SpeechRecognizer recognizer;
    /** The language it listens for, or empty for the one it's set to. */
    private String listenLanguage = "";

    /** What records the user for {@link #recordRequest}, into {@link #recording}. */
    private MediaRecorder recorder;
    private File recording;

    /** The activity's lifecycle, for CameraX: a NativeActivity has none of its own. */
    private static final class CameraLifecycle implements LifecycleOwner {
        private final LifecycleRegistry registry = new LifecycleRegistry(this);

        @NonNull
        @Override
        public Lifecycle getLifecycle() {
            return registry;
        }

        void moveTo(Lifecycle.State state) {
            registry.setCurrentState(state);
        }
    }

    private final CameraLifecycle cameraLifecycle = new CameraLifecycle();
    private ExecutorService cameraThread;
    private ProcessCameraProvider cameraProvider;
    /** Whether Rust wants the camera on: it can close it before it has opened. */
    private boolean cameraWanted;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        cameraLifecycle.moveTo(Lifecycle.State.CREATED);
        cameraThread = Executors.newSingleThreadExecutor();
        // mDNS needs multicast, which Android filters out unless asked
        WifiManager wifi = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        WifiManager.MulticastLock lock = wifi.createMulticastLock("almanac-mdns");
        lock.setReferenceCounted(false);
        lock.acquire();
        edgeToEdge();
        opened(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        opened(intent);
    }

    /** Hands Rust the link the app was opened with, unless it's only opened again from the recents. */
    private static void opened(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) return;
        if ((intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return;
        String link = intent.getDataString();
        if (link != null) Native.opened(link);
    }

    /**
     * NativeActivity gives the UI the whole window, under the system bars: their size (and the
     * keyboard's) goes to Rust, which keeps the content clear of them and the field being edited
     * above the keyboard. The surface needs focus for key events to arrive.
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
            // The keyboard is reported apart: it covers the bottom of the UI, which pans only as
            // far as the field being edited needs. Its inset can linger once it's gone, so only a
            // visible one counts.
            int ime = insets.isVisible(WindowInsetsCompat.Type.ime())
                    ? insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
                    : 0;
            Native.insets(bars.left / density, bars.top / density, bars.right / density,
                    bars.bottom / density, ime / density);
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
            case "pick_module": {
                pickRequest = id;
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType("*/*");
                intent.putExtra(Intent.EXTRA_MIME_TYPES,
                        new String[]{"application/wasm", "application/octet-stream", "*/*"});
                startActivityForResult(intent, REQ_PICK);
                break;
            }
            case "device_name": {
                String name = Settings.Global.getString(getContentResolver(), Settings.Global.DEVICE_NAME);
                if (name == null || name.trim().isEmpty()) name = Build.MODEL;
                reply(id, name.getBytes(StandardCharsets.UTF_8));
                break;
            }
            case "locales":
                reply(id, getResources().getConfiguration().getLocales().toLanguageTags()
                        .getBytes(StandardCharsets.UTF_8));
                break;
            case "vpn": {
                ConnectivityManager connectivity = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
                Network network = connectivity.getActiveNetwork();
                NetworkCapabilities capabilities = network == null ? null : connectivity.getNetworkCapabilities(network);
                boolean vpn = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN);
                reply(id, new byte[]{(byte) (vpn ? 1 : 0)});
                break;
            }
            case "camera_open":
                cameraWanted = true;
                if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
                    bindCamera();
                } else {
                    requestPermissions(new String[]{Manifest.permission.CAMERA}, REQ_CAMERA);
                }
                break;
            case "camera_close":
                cameraWanted = false;
                if (cameraProvider != null) cameraProvider.unbindAll();
                break;
            case "listen":
                if (listenRequest != 0) fail(listenRequest, "cancelled");
                listenRequest = id;
                listenLanguage = new String(data, StandardCharsets.UTF_8);
                if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                    startListening();
                } else {
                    requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_MICROPHONE);
                }
                break;
            case "listen_stop":
                if (recognizer != null) recognizer.stopListening();
                break;
            case "record":
                if (recordRequest != 0) finishRecording(false);
                recordRequest = id;
                if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                    startRecording();
                } else {
                    requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_MICROPHONE);
                }
                break;
            case "record_stop":
                if (recordRequest != 0) finishRecording(true);
                break;
            case "copy": {
                ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                clipboard.setPrimaryClip(ClipData.newPlainText("Almanac", new String(data, StandardCharsets.UTF_8)));
                reply(id, new byte[0]);
                break;
            }
            case "paste": {
                ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                ClipData clip = clipboard.getPrimaryClip();
                CharSequence text = clip != null && clip.getItemCount() > 0 ? clip.getItemAt(0).coerceToText(this) : "";
                reply(id, text.toString().getBytes(StandardCharsets.UTF_8));
                break;
            }
            case "move_to_back":
                moveTaskToBack(true);
                reply(id, new byte[0]);
                break;
            case "share": {
                // a report's file: its name and media type, each after its length, then the file
                ByteBuffer buffer = ByteBuffer.wrap(data);
                String name = readString(buffer);
                String type = readString(buffer).split(";")[0].trim();
                byte[] body = new byte[buffer.remaining()];
                buffer.get(body);
                File dir = new File(getCacheDir(), "reports");
                File[] old = dir.listFiles();
                if (old != null) for (File file : old) file.delete();
                dir.mkdirs();
                File file = new File(dir, name);
                Files.write(file.toPath(), body);
                Uri uri = FileProvider.getUriForFile(this, getPackageName() + ".reports", file);
                Intent send = new Intent(Intent.ACTION_SEND);
                send.setType(type.isEmpty() ? "application/octet-stream" : type);
                send.putExtra(Intent.EXTRA_STREAM, uri);
                send.setClipData(ClipData.newRawUri(name, uri));
                send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                startActivity(Intent.createChooser(send, name));
                reply(id, new byte[0]);
                break;
            }
            case "open_address":
                startActivity(new Intent(Intent.ACTION_VIEW,
                        Uri.parse(new String(data, StandardCharsets.UTF_8))));
                reply(id, new byte[0]);
                break;
            default:
                fail(id, "Unknown request " + op);
        }
    }

    /**
     * Sends the back camera's frames to Rust, small (they're shown in a small square and decoded
     * there), the newest only when Rust is behind.
     */
    private void bindCamera() {
        ListenableFuture<ProcessCameraProvider> future = ProcessCameraProvider.getInstance(this);
        future.addListener(() -> {
            if (!cameraWanted) return;
            ProcessCameraProvider provider;
            try {
                provider = future.get();
            } catch (Exception e) {
                Native.cameraError("camera-failed");
                return;
            }
            cameraProvider = provider;
            ResolutionSelector resolution = new ResolutionSelector.Builder()
                    .setResolutionStrategy(new ResolutionStrategy(new Size(640, 480),
                            ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER))
                    .build();
            ImageAnalysis analysis = new ImageAnalysis.Builder()
                    .setResolutionSelector(resolution)
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_RGBA_8888)
                    .build();
            analysis.setAnalyzer(cameraThread, image -> {
                try (ImageProxy frame = image) {
                    ImageProxy.PlaneProxy plane = frame.getPlanes()[0];
                    Native.cameraFrame(plane.getBuffer(), frame.getWidth(), frame.getHeight(),
                            plane.getRowStride(), frame.getImageInfo().getRotationDegrees());
                }
            });
            provider.unbindAll();
            try {
                provider.bindToLifecycle(cameraLifecycle, CameraSelector.DEFAULT_BACK_CAMERA, analysis);
            } catch (Exception e) {
                Native.cameraError("no-camera");
            }
        }, ContextCompat.getMainExecutor(this));
    }

    /**
     * Listens with the system's recognizer, on the device when it can, until the user stops
     * talking: the best guess at what they said goes to {@link #listenRequest}.
     */
    private void startListening() {
        if (!SpeechRecognizer.isRecognitionAvailable(this)) {
            finishListening(null, "no-speech-recognition");
            return;
        }
        if (recognizer != null) recognizer.destroy();
        recognizer = SpeechRecognizer.createSpeechRecognizer(this);
        recognizer.setRecognitionListener(new RecognitionListener() {
            @Override public void onResults(Bundle results) {
                ArrayList<String> heard = results.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION);
                if (heard == null || heard.isEmpty() || heard.get(0).trim().isEmpty()) {
                    finishListening(null, "nothing-heard");
                } else {
                    finishListening(heard.get(0), null);
                }
            }

            @Override public void onError(int error) {
                finishListening(null, listenError(error));
            }

            @Override public void onReadyForSpeech(Bundle params) {}
            @Override public void onBeginningOfSpeech() {}
            @Override public void onRmsChanged(float rms) {}
            @Override public void onBufferReceived(byte[] buffer) {}
            @Override public void onEndOfSpeech() {}
            @Override public void onPartialResults(Bundle partial) {}
            @Override public void onEvent(int type, Bundle params) {}
        });
        Intent intent = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
        intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM);
        intent.putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true);
        if (!listenLanguage.isEmpty()) {
            intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE, listenLanguage);
        }
        intent.putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, 1);
        recognizer.startListening(intent);
    }

    private void finishListening(String heard, String error) {
        if (recognizer != null) {
            recognizer.destroy();
            recognizer = null;
        }
        long id = listenRequest;
        listenRequest = 0;
        if (error != null) {
            fail(id, error);
        } else {
            reply(id, heard.getBytes(StandardCharsets.UTF_8));
        }
    }

    /**
     * Records the user, as AAC at 16 kHz (as much as speech needs), until Rust says to stop: the
     * recording goes to {@link #recordRequest}, for a model to turn into text.
     */
    private void startRecording() {
        recording = new File(getCacheDir(), "said.m4a");
        recorder = Build.VERSION.SDK_INT >= 31 ? new MediaRecorder(this) : new MediaRecorder();
        try {
            recorder.setAudioSource(MediaRecorder.AudioSource.VOICE_RECOGNITION);
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
            recorder.setAudioChannels(1);
            recorder.setAudioSamplingRate(16000);
            recorder.setAudioEncodingBitRate(32000);
            recorder.setOutputFile(recording.getPath());
            recorder.prepare();
            recorder.start();
        } catch (Exception e) {
            recorder.release();
            recorder = null;
            long id = recordRequest;
            recordRequest = 0;
            fail(id, "microphone-failed: " + e.getMessage());
        }
    }

    /** Stops recording, and sends what was recorded if `send`, or else fails the request. */
    private void finishRecording(boolean send) {
        long id = recordRequest;
        recordRequest = 0;
        if (recorder == null) {
            fail(id, "cancelled");
            return;
        }
        boolean heard = true;
        try {
            recorder.stop();
        } catch (RuntimeException e) {
            // stopped before anything was recorded
            heard = false;
        }
        recorder.release();
        recorder = null;
        try {
            if (!send) {
                fail(id, "cancelled");
            } else if (!heard) {
                fail(id, "nothing-heard");
            } else {
                reply(id, Files.readAllBytes(recording.toPath()));
            }
        } catch (Exception e) {
            fail(id, "recording-unreadable: " + e.getMessage());
        } finally {
            recording.delete();
        }
    }

    private static String listenError(int error) {
        switch (error) {
            case SpeechRecognizer.ERROR_NO_MATCH:
            case SpeechRecognizer.ERROR_SPEECH_TIMEOUT:
                return "nothing-heard";
            case SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS:
                return "microphone-denied";
            case SpeechRecognizer.ERROR_NETWORK:
            case SpeechRecognizer.ERROR_NETWORK_TIMEOUT:
            case SpeechRecognizer.ERROR_SERVER:
                return "speech-network";
            case SpeechRecognizer.ERROR_RECOGNIZER_BUSY:
                return "speech-busy";
            default:
                return "speech-failed: " + error;
        }
    }

    /** A string after its length (4 bytes, big endian). */
    private static String readString(ByteBuffer buffer) {
        byte[] bytes = new byte[buffer.getInt()];
        buffer.get(bytes);
        return new String(bytes, StandardCharsets.UTF_8);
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
        if (requestCode == REQ_MICROPHONE) {
            boolean granted = grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED;
            String denied = "microphone-denied";
            if (recordRequest != 0) {
                if (granted) {
                    startRecording();
                } else {
                    long id = recordRequest;
                    recordRequest = 0;
                    fail(id, denied);
                }
            }
            if (listenRequest != 0) {
                if (granted) {
                    startListening();
                } else {
                    finishListening(null, denied);
                }
            }
            return;
        }
        if (requestCode == REQ_CAMERA) {
            if (!cameraWanted) return;
            if (grantResults.length > 0 && grantResults[0] == PackageManager.PERMISSION_GRANTED) {
                bindCamera();
            } else {
                Native.cameraError("camera-denied");
            }
            return;
        }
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
        String name = "module";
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
    protected void onResume() {
        super.onResume();
        cameraLifecycle.moveTo(Lifecycle.State.RESUMED);
    }

    @Override
    protected void onPause() {
        cameraLifecycle.moveTo(Lifecycle.State.CREATED);
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        android.os.Process.killProcess(android.os.Process.myPid());
        super.onDestroy();
    }
}
