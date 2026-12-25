package almanac.android;

/** The native side (app/src/platform/android.rs and camera.rs). */
public final class Native {
    private Native() {}

    /** The answer to {@link AlmanacActivity#request}: `data`, or `error`. */
    static native void result(long id, byte[] data, String error);

    /** Room taken by the system bars, and the keyboard's height (0 when hidden), in logical pixels. */
    static native void insets(float left, float top, float right, float bottom, float keyboard);

    /** An invite's link was opened with the app. */
    static native void opened(String link);

    /** A camera frame: RGBA8888, `rowStride` bytes a row, to be turned `rotation` degrees. */
    static native void cameraFrame(java.nio.ByteBuffer buffer, int width, int height, int rowStride, int rotation);

    /** Why the camera can't be used. */
    static native void cameraError(String message);
}
