// The fingerprint reader of a device in a container (#210), whose image has none: the fingerprint HAL
// (`android.hardware.biometrics.fingerprint.IFingerprint`, version 3 of the AIDL interface) that init starts with
// `app_process`, before the framework: `CLASSPATH=<dex> app_process /system/bin SimeeFingerprint <socket>`.
//
// The finger is emu's. At the other end of the socket is the host's side of the emulator's fingerprint HAL
// (`emu_vmm::pipe::fingerprint`), and this speaks its protocol, each message behind its length in four hex digits:
// `listen`, then `on:<finger>` when one touches the sensor and `off` when it is lifted. Enrolling a finger takes two
// touches and a finger that isn't enrolled locks the reader for a while, as on the emulator. Its tokens aren't signed, as
// the emulator's aren't.

import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import java.io.DataInputStream;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.SecureRandom;
import java.util.HashSet;
import java.util.Set;
import java.util.TreeSet;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;

public final class SimeeFingerprint {
    private static final String PACKAGE = "android.hardware.biometrics.fingerprint.";
    private static final String CALLBACK = PACKAGE + "ISessionCallback";
    private static final int VERSION = 3;
    private static final int MAX_FINGERS = 5;
    /** `SensorStrength`, `FingerprintSensorType`, `AcquiredInfo` and `HardwareAuthenticatorType`. */
    private static final byte STRONG = 2, REAR = 1, GOOD = 1;
    private static final int FINGERPRINT = 2;
    /** `Error`, and why, as the emulator's HAL numbers it. */
    private static final byte UNABLE_TO_PROCESS = 2, CANCELED = 5;
    private static final int NO_MAC = 1, WRONG_CHALLENGE = 2, BUSY = 3, ENROLL_FAILED = 4;

    private static final int FIRST = IBinder.FIRST_CALL_TRANSACTION;

    /** Everything happens here, one thing at a time, so the framework hears of it in order. */
    private static final ScheduledExecutorService WORK = Executors.newSingleThreadScheduledExecutor();
    private static final SecureRandom RANDOM = new SecureRandom();
    /** The framework's last one, which the finger is for. */
    private static Session session;

    /** Writes the arguments of a callback. */
    private interface Body {
        void write(Parcel p);
    }

    /** What every stable AIDL interface answers. */
    private abstract static class Service extends Binder {
        final String name;

        Service(String name) {
            this.name = name;
            attachInterface(null, name);
            stable(this);
        }

        abstract boolean call(int method, Parcel data, Parcel reply);

        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
            if (code < FIRST || code > LAST_CALL_TRANSACTION) return super.onTransact(code, data, reply, flags);
            data.enforceInterface(name);
            // None for a call that waits for no answer.
            if (reply != null) reply.writeNoException();
            if (code == FIRST + 0xfffffe) { // getInterfaceVersion
                reply.writeInt(VERSION);
            } else if (code == FIRST + 0xfffffd) { // getInterfaceHash, which no one compares
                reply.writeString("notfrozen");
            } else {
                return call(code - FIRST + 1, data, reply);
            }
            return true;
        }
    }

    public static void main(String[] args) throws Exception {
        Service hal = new Service(PACKAGE + "IFingerprint") {
            @Override
            boolean call(int method, Parcel data, Parcel reply) {
                switch (method) {
                    case 1: // getSensorProps, an array of one
                        reply.writeInt(1);
                        object(reply, SimeeFingerprint::properties);
                        return true;
                    case 2: { // createSession
                        data.readInt(); // the one sensor
                        Session next = new Session(data.readInt(), data.readStrongBinder());
                        work(() -> session = next);
                        reply.writeStrongBinder(next);
                        return true;
                    }
                    default:
                        return false;
                }
            }
        };
        // Not in the SDK. The framework waits for this service, so it is there whatever becomes of the socket.
        Class.forName("android.os.ServiceManager").getMethod("addService", String.class, IBinder.class)
                .invoke(null, hal.name + "/default", hal);
        listen(args[0]);
        // Without emu no finger comes: init starts the next one.
        System.exit(1);
    }

    /** A service that a manifest declares has to say that it is stable, which isn't in the SDK. */
    private static void stable(Binder b) {
        try {
            java.lang.reflect.Method mark = Binder.class.getDeclaredMethod("markVintfStability");
            mark.setAccessible(true);
            mark.invoke(b);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException(e);
        }
    }

    private static void log(String what) {
        System.err.println("simee-fingerprint: " + what);
    }

    private static void work(Runnable r) {
        WORK.execute(() -> {
            try {
                r.run();
            } catch (RuntimeException e) {
                log("" + e);
            }
        });
    }

    /** Hands the fingers that touch the sensor to the session, until emu is gone. */
    private static void listen(String path) {
        try (LocalSocket socket = new LocalSocket()) {
            socket.connect(new LocalSocketAddress(path, LocalSocketAddress.Namespace.FILESYSTEM));
            socket.getOutputStream().write("0006listen".getBytes(StandardCharsets.US_ASCII));
            DataInputStream in = new DataInputStream(socket.getInputStream());
            while (true) {
                byte[] head = new byte[4];
                in.readFully(head);
                byte[] body = new byte[Integer.parseInt(new String(head, StandardCharsets.US_ASCII), 16)];
                in.readFully(body);
                String message = new String(body, StandardCharsets.US_ASCII);
                if (!message.startsWith("on:")) continue;
                int finger = Integer.parseInt(message.substring(3));
                work(() -> {
                    if (session != null) session.touched(finger);
                });
            }
        } catch (IOException | RuntimeException e) {
            log("emu is gone: " + e);
        }
    }

    /** One user's use of the reader. */
    private static final class Session extends Service {
        private final IBinder callback;
        private final Enrolled enrolled;
        private final Set<Long> challenges = new HashSet<>();

        /** What the next touch is for; `operation` counts them, so that a late cancel stops no other. */
        private Waiting waiting = Waiting.NOTHING;
        private int operation;
        private long authenticating, enrollingFor;
        private boolean touchedOnce;

        /** Fingers refused in a row, and until when none is taken: 0 for now, `FOREVER` until the screen lock's PIN. */
        private int refused;
        private long lockedUntil, forgottenAt;
        private static final long FOREVER = Long.MAX_VALUE;

        Session(int user, IBinder callback) {
            super(PACKAGE + "ISession");
            this.callback = callback;
            enrolled = new Enrolled(user);
        }

        @Override
        boolean call(int method, Parcel data, Parcel reply) {
            switch (method) {
                case 1: // generateChallenge
                    work(() -> {
                        long challenge = random();
                        challenges.add(challenge);
                        tell(1, p -> p.writeLong(challenge));
                    });
                    return true;
                case 2: { // revokeChallenge
                    long challenge = data.readLong();
                    work(() -> {
                        challenges.remove(challenge);
                        tell(2, p -> p.writeLong(challenge));
                    });
                    return true;
                }
                case 3: // enroll
                case 16: { // enrollWithContext
                    Token token = new Token(data);
                    reply.writeStrongBinder(start(Waiting.ENROLL, () -> {
                        enrollingFor = token.user;
                        touchedOnce = false;
                    }, token));
                    return true;
                }
                case 4: // authenticate
                case 15: { // authenticateWithContext
                    long id = data.readLong();
                    reply.writeStrongBinder(start(Waiting.AUTHENTICATE, () -> authenticating = id, null));
                    return true;
                }
                case 5: // detectInteraction
                case 17: // detectInteractionWithContext
                    reply.writeStrongBinder(start(Waiting.INTERACTION, () -> { }, null));
                    return true;
                case 6: // enumerateEnrollments
                    work(() -> tell(12, p -> p.writeIntArray(enrolled.list())));
                    return true;
                case 7: { // removeEnrollments
                    int[] fingers = data.createIntArray();
                    work(() -> {
                        for (int f : fingers) enrolled.fingers.remove(f);
                        enrolled.save();
                        tell(13, p -> p.writeIntArray(fingers));
                    });
                    return true;
                }
                case 8: // getAuthenticatorId
                    work(() -> tell(14, p -> p.writeLong(enrolled.id)));
                    return true;
                case 9: // invalidateAuthenticatorId
                    work(() -> {
                        enrolled.id = random();
                        enrolled.save();
                        tell(15, p -> p.writeLong(enrolled.id));
                    });
                    return true;
                case 10: { // resetLockout
                    Token token = new Token(data);
                    work(() -> {
                        int wrong = wrong(token);
                        if (wrong != 0) {
                            error(UNABLE_TO_PROCESS, wrong);
                            return;
                        }
                        refused = 0;
                        lockedUntil = 0;
                        tell(10, p -> { }); // onLockoutCleared
                    });
                    return true;
                }
                case 11: // close
                    work(() -> {
                        challenges.clear();
                        waiting = Waiting.NOTHING;
                        if (session == this) session = null;
                        tell(16, p -> { }); // onSessionClosed
                    });
                    return true;
                default: // the display's touches, for a reader under it
                    return method >= 12 && method <= 22;
            }
        }

        /** Waits for a finger once what came before is done; the answer cancels it. */
        private IBinder start(Waiting what, Runnable begin, Token token) {
            int[] mine = {0};
            work(() -> {
                int wrong = token == null ? 0 : wrong(token);
                if (wrong == 0 && waiting != Waiting.NOTHING) wrong = BUSY;
                if (wrong != 0) {
                    error(UNABLE_TO_PROCESS, wrong);
                    return;
                }
                mine[0] = ++operation;
                waiting = what;
                begin.run();
            });
            return new Service("android.hardware.biometrics.common.ICancellationSignal") {
                @Override
                boolean call(int method, Parcel data, Parcel reply) {
                    if (method != 1) return false;
                    work(() -> {
                        // Over already: the framework has its end, and a second one would end what came next.
                        if (waiting == Waiting.NOTHING || mine[0] != operation) return;
                        waiting = Waiting.NOTHING;
                        error(CANCELED, 0);
                    });
                    return true;
                }
            };
        }

        /** Why `token` doesn't prove that the user gave the screen lock's PIN, 0 when it does. */
        private int wrong(Token token) {
            return !token.signed ? NO_MAC : challenges.contains(token.challenge) ? 0 : WRONG_CHALLENGE;
        }

        void touched(int finger) {
            switch (waiting) {
                case ENROLL:
                    enroll(finger);
                    break;
                case AUTHENTICATE:
                    authenticate(finger);
                    break;
                case INTERACTION:
                    waiting = Waiting.NOTHING;
                    tell(11, p -> { }); // onInteractionDetected
                    break;
                default:
                    break;
            }
        }

        private void enroll(int finger) {
            acquired();
            int left = touchedOnce ? 0 : 1;
            if (left == 0) {
                waiting = Waiting.NOTHING;
                if (!enrolled.fingers.add(finger)) {
                    error(UNABLE_TO_PROCESS, ENROLL_FAILED);
                    return;
                }
                enrolled.user = enrollingFor;
                enrolled.id = random();
                enrolled.save();
            }
            touchedOnce = true;
            tell(5, p -> { // onEnrollmentProgress
                p.writeInt(finger);
                p.writeInt(left);
            });
        }

        private void authenticate(int finger) {
            long now = SystemClock.elapsedRealtime();
            if (lockedUntil == FOREVER) {
                waiting = Waiting.NOTHING;
                tell(9, p -> { }); // onLockoutPermanent
                return;
            }
            acquired();
            if (lockedUntil > now) {
                waiting = Waiting.NOTHING;
                long left = lockedUntil - now;
                tell(8, p -> p.writeLong(left)); // onLockoutTimed
                long until = lockedUntil;
                WORK.schedule(() -> {
                    if (lockedUntil == until) tell(10, p -> { }); // onLockoutCleared
                }, left, TimeUnit.MILLISECONDS);
                return;
            }
            if (enrolled.fingers.contains(finger)) {
                waiting = Waiting.NOTHING;
                refused = 0;
                lockedUntil = 0;
                tell(6, p -> { // onAuthenticationSucceeded
                    p.writeInt(finger);
                    object(p, t -> {
                        t.writeLong(authenticating);
                        t.writeLong(enrolled.user);
                        t.writeLong(enrolled.id);
                        t.writeInt(FINGERPRINT);
                        object(t, time -> time.writeLong(now));
                        t.writeByteArray(new byte[0]);
                    });
                });
                return;
            }
            // The longer someone tries, the longer they wait; who stops for a while starts over.
            if (now > forgottenAt) refused = 0;
            refused++;
            if (refused >= 10) {
                lockedUntil = FOREVER;
                waiting = Waiting.NOTHING;
                tell(9, p -> { }); // onLockoutPermanent
                return;
            }
            lockedUntil = now + (refused >= 5 ? 10_000 : refused >= 3 ? 3_000 : 500);
            forgottenAt = now + (refused >= 5 ? 600_000 : refused >= 3 ? 60_000 : 10_000);
            tell(7, p -> { }); // onAuthenticationFailed
        }

        private void acquired() {
            tell(3, p -> {
                p.writeByte(GOOD);
                p.writeInt(0);
            });
        }

        private void error(byte error, int why) {
            tell(4, p -> {
                p.writeByte(error);
                p.writeInt(why);
            });
        }

        private void tell(int method, Body arguments) {
            Parcel data = Parcel.obtain(), reply = Parcel.obtain();
            try {
                data.writeInterfaceToken(CALLBACK);
                arguments.write(data);
                callback.transact(FIRST + method - 1, data, reply, 0);
                reply.readException();
            } catch (RemoteException e) {
                log("the framework is gone: " + e);
            } finally {
                reply.recycle();
                data.recycle();
            }
        }
    }

    private enum Waiting { NOTHING, ENROLL, AUTHENTICATE, INTERACTION }

    /** `HardwareAuthToken`: that the user gave the screen lock's PIN, for one challenge. */
    private static final class Token {
        final long challenge, user;
        final boolean signed;

        Token(Parcel p) {
            p.readInt(); // it is there
            p.readInt(); // its size
            challenge = p.readLong();
            user = p.readLong();
            p.readLong(); // the authenticator
            p.readInt(); // and its type
            if (p.readInt() != 0) { // when
                p.readInt();
                p.readLong();
            }
            byte[] mac = p.createByteArray();
            signed = mac != null && mac.length > 0;
        }
    }

    /** A user's fingers, in the directory Android keeps for them. */
    private static final class Enrolled {
        private final File file;
        final Set<Integer> fingers = new TreeSet<>();
        /** The user as the screen lock's tokens name them, and what this set of fingers is called. */
        long user, id;

        Enrolled(int user) {
            file = new File("/data/vendor_de/" + user + "/fpdata/simee.txt");
            if (!file.exists()) return;
            try {
                String[] w = new String(Files.readAllBytes(file.toPath()), StandardCharsets.US_ASCII).trim().split(" ");
                this.user = Long.parseLong(w[0]);
                id = Long.parseLong(w[1]);
                for (int i = 2; i < w.length; i++) fingers.add(Integer.parseInt(w[i]));
            } catch (IOException | RuntimeException e) {
                log("no fingers in " + file + ": " + e);
            }
        }

        int[] list() {
            int[] all = new int[fingers.size()];
            int i = 0;
            for (int f : fingers) all[i++] = f;
            return all;
        }

        void save() {
            StringBuilder s = new StringBuilder().append(user).append(' ').append(id);
            for (int f : fingers) s.append(' ').append(f);
            File next = new File(file.getPath() + ".new");
            try {
                Files.write(next.toPath(), s.append('\n').toString().getBytes(StandardCharsets.US_ASCII));
                if (!next.renameTo(file)) throw new IOException("can't rename " + next);
            } catch (IOException e) {
                log("the fingers are gone after a restart: " + e);
            }
        }
    }

    /** Never 0, which is no one. */
    private static long random() {
        return (RANDOM.nextLong() >>> 1) | 1;
    }

    /** `SensorProps`: the emulator's reader, on the back. */
    private static void properties(Parcel p) {
        object(p, common -> {
            common.writeInt(0); // its id
            common.writeByte(STRONG);
            common.writeInt(MAX_FINGERS);
            common.writeInt(1); // one component
            object(common, c -> {
                for (String s : new String[] {"FingerprintSensor", "simee/fingerprint/aidl", "1", "00000001", ""}) c.writeString(s);
            });
        });
        p.writeByte(REAR);
        p.writeInt(1); // one place
        object(p, place -> {
            for (int i = 0; i < 4; i++) place.writeInt(0); // the display, x, y and radius
            place.writeString("");
        });
        p.writeInt(0); // no gestures
        p.writeInt(1); // it sees that there is a finger
        p.writeInt(0); // the display's touches and its light aren't its business
        p.writeInt(0);
        p.writeInt(0); // nor how a touch on it looks
    }

    /** A parcelable: that it is there, its size, and its fields. A reader takes fields that are missing as unset. */
    private static void object(Parcel p, Body fields) {
        p.writeInt(1);
        int start = p.dataPosition();
        p.writeInt(0);
        fields.write(p);
        int end = p.dataPosition();
        p.setDataPosition(start);
        p.writeInt(end - start);
        p.setDataPosition(end);
    }
}
