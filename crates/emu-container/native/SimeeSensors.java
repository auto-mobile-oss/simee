// The sensors of a device in a container (#210), whose image has none: a sensors HAL
// (`android.hardware.sensors@1.0::ISensors`, the version whose events go through binder alone) that init starts with
// `app_process`, before the framework:
// `CLASSPATH=<dex> app_process /system/bin SimeeSensors <socket>`.
//
// The values are emu's. At the other end of the socket is the host's side of the emulator's sensors HAL
// (`emu_vmm::pipe::sensors`), and this speaks its protocol, each message behind its length in four hex digits:
// `list-sensors`, answered with a mask of sensors; `set:<name>:<0|1>` and `set-delay:<ms>`; and back come
// `<name>:<value>[:<value>...]`, when a sensor is turned on and whenever its value changes. A continuous sensor's
// last value is repeated here at the rate its listeners ask for, so nothing crosses while the device lies still.

import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.HwBinder;
import android.os.HwBlob;
import android.os.HwParcel;
import android.os.RemoteException;
import android.os.SystemClock;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

public final class SimeeSensors extends HwBinder {
    private static final String INTERFACE = "android.hardware.sensors@1.0::ISensors";
    private static final String BASE = "android.hidl.base@1.0::IBase";

    private static final int OK = 0, BAD_VALUE = -22, INVALID_OPERATION = -38;
    /** Sizes of `SensorInfo`, `Event` and `hidl_vec` in the interface. */
    private static final int INFO = 112, EVENT = 80, VEC = 16;
    /** `SensorFlagBits`. */
    private static final int WAKE_UP = 1, ON_CHANGE = 2;
    private static final byte ACCURACY_HIGH = 3;
    /** `SensorType.META_DATA`, whose event says that a flush is complete. */
    private static final int META_DATA = 0, FLUSH_COMPLETE = 1;
    private static final long MAX_PERIOD_NS = 500_000_000;

    /** One sensor, as the emulator's own HAL describes it. */
    private static final class Sensor {
        final int bit, type, flags;
        final String protocol, name, kind;
        final float max, resolution, power;
        /** The shortest time between two events, 0 for a sensor that reports changes only. */
        final int minDelayUs;

        boolean on, changed;
        float[] value;
        long period = MAX_PERIOD_NS, next;

        Sensor(int bit, String protocol, String name, int type, String kind, double max, double resolution, double power, int flags) {
            this.bit = bit;
            this.protocol = protocol;
            this.name = "Goldfish " + name;
            this.type = type;
            this.kind = "android.sensor." + kind;
            this.max = (float) max;
            this.resolution = (float) resolution;
            this.power = (float) power;
            this.flags = flags;
            this.minDelayUs = (flags & ON_CHANGE) != 0 ? 0 : 10_000;
        }

        /** 0 names no sensor. */
        int handle() {
            return bit + 1;
        }

        boolean continuous() {
            return minDelayUs > 0;
        }

        /** Whether the interface has an accuracy after the three values. */
        boolean accurate() {
            return type <= 4;
        }
    }

    /** `bit` is the sensor's place in the emulator's mask. */
    private static final Sensor[] ALL = {
        new Sensor(0, "acceleration", "3-axis Accelerometer", 1, "accelerometer", 39.3, 1 / 4032.0, 3, 0),
        new Sensor(1, "gyroscope", "3-axis Gyroscope", 4, "gyroscope", 16.46, 0.001, 3, 0),
        new Sensor(2, "magnetic", "3-axis Magnetic field sensor", 2, "magnetic_field", 2000, 0.5, 6.7, 0),
        new Sensor(3, "orientation", "Orientation sensor", 3, "orientation", 360, 1, 9.7, 0),
        new Sensor(4, "temperature", "Ambient Temperature sensor", 13, "ambient_temperature", 80, 1, 0, ON_CHANGE),
        new Sensor(5, "proximity", "Proximity sensor", 8, "proximity", 1, 1, 20, ON_CHANGE | WAKE_UP),
        new Sensor(6, "light", "Light sensor", 5, "light", 40000, 1, 20, ON_CHANGE),
        new Sensor(7, "pressure", "Pressure sensor", 6, "pressure", 800, 1, 20, 0),
        new Sensor(8, "humidity", "Humidity sensor", 12, "relative_humidity", 100, 1, 20, ON_CHANGE),
        new Sensor(9, "magnetic-uncalibrated", "3-axis Magnetic field sensor (uncalibrated)", 14, "magnetic_field_uncalibrated", 2000, 0.5, 6.7, 0),
        new Sensor(10, "gyroscope-uncalibrated", "3-axis Gyroscope (uncalibrated)", 16, "gyroscope_uncalibrated", 16.46, 0.001, 3, 0),
        new Sensor(11, "hinge-angle0", "hinge sensor0 (in degrees)", 36, "hinge_angle", 360, 1, 3, ON_CHANGE | WAKE_UP),
        new Sensor(12, "hinge-angle1", "hinge sensor1 (in degrees)", 36, "hinge_angle", 360, 1, 3, ON_CHANGE | WAKE_UP),
        new Sensor(13, "hinge-angle2", "hinge sensor2 (in degrees)", 36, "hinge_angle", 360, 1, 3, ON_CHANGE | WAKE_UP),
        new Sensor(17, "acceleration-uncalibrated", "3-axis Accelerometer (uncalibrated)", 35, "accelerometer_uncalibrated", 39.3, 1 / 4032.0, 3, 0),
    };

    /** What the framework gets: a sensor's value at a time, or the end of a flush. */
    private static final class Event {
        final int handle, type;
        final long time;
        final float[] value;
        final boolean accurate;

        Event(Sensor s, long time) {
            handle = s.handle();
            type = s.type;
            this.time = time;
            value = s.value;
            accurate = s.accurate();
        }

        Event(int flushed) {
            handle = flushed;
            type = META_DATA;
            time = 0;
            value = new float[0];
            accurate = false;
        }
    }

    /** Those the device has. */
    private final List<Sensor> sensors = new ArrayList<>();
    /** Handles whose flush no event has answered yet. */
    private final ArrayDeque<Integer> flushes = new ArrayDeque<>();
    /** Counts the framework's starts: a poll of an earlier one ends. */
    private int generation;
    private OutputStream host;

    public static void main(String[] args) throws Exception {
        HwBinder.configureRpcThreadpool(4, true);
        SimeeSensors hal = new SimeeSensors();
        // The framework waits for this service, so it is there whatever becomes of the socket.
        try {
            hal.connect(args[0]);
        } catch (IOException | RuntimeException e) {
            System.err.println("simee-sensors: no sensors: " + e);
        }
        hal.registerService("default");
        HwBinder.joinRpcThreadpool();
    }

    private void connect(String path) throws IOException {
        LocalSocket socket = new LocalSocket();
        socket.connect(new LocalSocketAddress(path, LocalSocketAddress.Namespace.FILESYSTEM));
        DataInputStream in = new DataInputStream(socket.getInputStream());
        host = socket.getOutputStream();
        tell("list-sensors");
        int mask = Integer.parseInt(message(in));
        for (Sensor s : ALL) {
            if ((mask >> s.bit & 1) != 0) sensors.add(s);
        }
        tell("set-delay:10");
        Thread reader = new Thread(() -> {
            try {
                while (true) arrived(message(in));
            } catch (IOException | RuntimeException e) {
                System.err.println("simee-sensors: emu is gone: " + e);
            }
        }, "values");
        reader.setDaemon(true);
        reader.start();
    }

    private static String message(DataInputStream in) throws IOException {
        byte[] head = new byte[4];
        in.readFully(head);
        byte[] body = new byte[Integer.parseInt(new String(head, StandardCharsets.US_ASCII), 16)];
        in.readFully(body);
        return new String(body, StandardCharsets.US_ASCII);
    }

    private synchronized void tell(String message) {
        if (host == null) return;
        try {
            host.write(String.format("%04x%s", message.length(), message).getBytes(StandardCharsets.US_ASCII));
        } catch (IOException e) {
            host = null;
        }
    }

    private synchronized void arrived(String message) {
        String[] w = message.split(":");
        for (Sensor s : sensors) {
            if (!s.protocol.equals(w[0])) continue;
            float[] value = new float[w.length - 1];
            for (int i = 0; i < value.length; i++) value[i] = Float.parseFloat(w[i + 1]);
            s.value = value;
            s.changed = true;
            // A continuous sensor's next event is due at its own time.
            if (s.on) notifyAll();
        }
    }

    private Sensor of(int handle) {
        for (Sensor s : sensors) {
            if (s.handle() == handle) return s;
        }
        return null;
    }

    private synchronized int activate(int handle, boolean on) {
        Sensor s = of(handle);
        if (s == null) return BAD_VALUE;
        if (s.on != on) {
            s.on = on;
            // emu answers with the value of now; the one from before is old.
            if (on && host != null) s.value = null;
            s.next = 0;
            tell("set:" + s.protocol + (on ? ":1" : ":0"));
            notifyAll();
        }
        return OK;
    }

    private synchronized int batch(int handle, long period) {
        Sensor s = of(handle);
        if (s == null) return BAD_VALUE;
        s.period = Math.max(s.minDelayUs * 1000L, Math.min(period, MAX_PERIOD_NS));
        s.next = 0;
        notifyAll();
        return OK;
    }

    private synchronized int flush(int handle) {
        Sensor s = of(handle);
        if (s == null || !s.on) return BAD_VALUE;
        flushes.add(handle);
        notifyAll();
        return OK;
    }

    /** The events that are due, as many as `max`, after waiting for the first. A framework that starts asks for none. */
    private synchronized List<Event> poll(int max) {
        List<Event> events = new ArrayList<>();
        if (max <= 0) {
            generation++;
            flushes.clear();
            for (Sensor s : sensors) activate(s.handle(), false);
            notifyAll();
            return events;
        }
        int mine = generation;
        while (mine == generation) {
            while (!flushes.isEmpty() && events.size() < max) {
                events.add(new Event(flushes.remove()));
            }
            long now = SystemClock.elapsedRealtimeNanos(), due = Long.MAX_VALUE;
            for (Sensor s : sensors) {
                if (!s.on || s.value == null) continue;
                if (s.continuous() ? s.next > now : !s.changed) {
                    if (s.continuous()) due = Math.min(due, s.next);
                    continue;
                }
                if (events.size() == max) break;
                s.changed = false;
                // On the beat, unless it was missed.
                s.next += s.period;
                if (s.next <= now) s.next = now + s.period;
                events.add(new Event(s, now));
            }
            if (!events.isEmpty()) return events;
            try {
                if (due == Long.MAX_VALUE) {
                    wait();
                } else {
                    wait((due - now) / 1_000_000, (int) ((due - now) % 1_000_000));
                }
            } catch (InterruptedException e) {
                return events;
            }
        }
        return events;
    }

    /** The events or sensors in `items`, `count` of them, as the interface's vector. */
    private static HwBlob vector(HwBlob items, int count) {
        HwBlob v = new HwBlob(VEC);
        v.putInt32(8, count);
        v.putBool(12, false);
        v.putBlob(0, items);
        return v;
    }

    private static HwBlob infos(List<Sensor> sensors) {
        HwBlob b = new HwBlob(sensors.size() * INFO);
        for (int i = 0; i < sensors.size(); i++) {
            Sensor s = sensors.get(i);
            int at = i * INFO;
            b.putInt32(at, s.handle());
            b.putString(at + 8, s.name);
            b.putString(at + 24, "The Android Open Source Project");
            b.putInt32(at + 40, 1); // its version
            b.putInt32(at + 44, s.type);
            b.putString(at + 48, s.kind);
            b.putFloat(at + 64, s.max);
            b.putFloat(at + 68, s.resolution);
            b.putFloat(at + 72, s.power);
            b.putInt32(at + 76, s.minDelayUs);
            b.putInt32(at + 80, 0); // no queue of its own
            b.putInt32(at + 84, 0);
            b.putString(at + 88, ""); // no permission of its own
            b.putInt32(at + 104, s.continuous() ? (int) (MAX_PERIOD_NS / 1000) : 0);
            b.putInt32(at + 108, s.flags);
        }
        return b;
    }

    private static HwBlob blob(List<Event> events) {
        HwBlob b = new HwBlob(events.size() * EVENT);
        for (int i = 0; i < events.size(); i++) {
            Event e = events.get(i);
            int at = i * EVENT;
            b.putInt64(at, e.time);
            b.putInt32(at + 8, e.handle);
            b.putInt32(at + 12, e.type);
            if (e.type == META_DATA) b.putInt32(at + 16, FLUSH_COMPLETE);
            for (int k = 0; k < e.value.length && k < 16; k++) b.putFloat(at + 16 + 4 * k, e.value[k]);
            if (e.accurate) b.putInt8(at + 28, ACCURACY_HIGH);
        }
        return b;
    }

    private static void result(HwParcel reply, int result) {
        reply.writeStatus(HwParcel.STATUS_SUCCESS);
        reply.writeInt32(result);
        reply.send();
    }

    /** What every interface of this kind answers (`android.hidl.base@1.0::IBase`). */
    private static void base(int code, HwParcel request, HwParcel reply) {
        switch (code) {
            case 0x0f43484e: // interfaceChain
                request.enforceInterface(BASE);
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeStringVector(new ArrayList<>(Arrays.asList(INTERFACE, BASE)));
                reply.send();
                break;
            case 0x0f445343: // interfaceDescriptor
                request.enforceInterface(BASE);
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeString(INTERFACE);
                reply.send();
                break;
            case 0x0f485348: // getHashChain: 32 bytes for each of the two, unknown here
                request.enforceInterface(BASE);
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeBuffer(vector(new HwBlob(64), 2));
                reply.send();
                break;
            case 0x0f504e47: // ping
            case 0x0f444247: // debug, with nothing to say
                request.enforceInterface(BASE);
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.send();
                break;
            case 0x0f524546: { // getDebugInfo
                request.enforceInterface(BASE);
                HwBlob info = new HwBlob(24);
                info.putInt32(0, android.os.Process.myPid());
                info.putInt64(8, 0);
                info.putInt32(16, 0); // an unknown architecture
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeBuffer(info);
                reply.send();
                break;
            }
            default: // one-way, or nothing the framework asks of Java
                break;
        }
    }

    @Override
    public void onTransact(int code, HwParcel request, HwParcel reply, int flags) throws RemoteException {
        if (code >= 1 && code <= 10) request.enforceInterface(INTERFACE);
        switch (code) {
            case 1: { // getSensorsList
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeBuffer(vector(infos(sensors), sensors.size()));
                reply.send();
                break;
            }
            case 2: // setOperationMode: the normal one only
                result(reply, request.readInt32() == 0 ? OK : INVALID_OPERATION);
                break;
            case 3:
                result(reply, activate(request.readInt32(), request.readBool()));
                break;
            case 4: {
                List<Event> events = poll(request.readInt32());
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeInt32(OK);
                reply.writeBuffer(vector(blob(events), events.size()));
                reply.writeBuffer(vector(new HwBlob(0), 0));
                reply.send();
                break;
            }
            case 5: // with the longest time a batch may wait, which none does
                result(reply, batch(request.readInt32(), request.readInt64()));
                break;
            case 6:
                result(reply, flush(request.readInt32()));
                break;
            case 7: // injectSensorData
                result(reply, INVALID_OPERATION);
                break;
            case 8: // registerDirectChannel
            case 10: // configDirectReport
                reply.writeStatus(HwParcel.STATUS_SUCCESS);
                reply.writeInt32(INVALID_OPERATION);
                reply.writeInt32(-1);
                reply.send();
                break;
            case 9: // unregisterDirectChannel
                result(reply, INVALID_OPERATION);
                break;
            default:
                base(code, request, reply);
        }
    }
}
