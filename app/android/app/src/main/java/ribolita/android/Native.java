package ribolita.android;

/** The native side (app/src/platform/android.rs). */
public final class Native {
    private Native() {}

    /** The answer to {@link RibolitaActivity#request}: `data`, or `error`. */
    static native void result(long id, byte[] data, String error);

    /** Room taken by the system bars and the keyboard, in logical pixels. */
    static native void insets(float left, float top, float right, float bottom);
}
