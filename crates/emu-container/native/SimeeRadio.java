// The radio of a device in a container (#210), whose image has none: the radio HAL
// (`android.hardware.radio.*`, version 3 of the AIDL interfaces) that init starts with `app_process`:
// `CLASSPATH=<dex> app_process /system/bin SimeeRadio <socket>`.
//
// The modem is emu's (`emu_vmm::modem`), the one a virtual machine has: AT commands and their answers on the socket,
// each line ending in `\r`. This turns the framework's requests into them, and the modem's unsolicited lines into
// indications. There is no IRadioData: a container's network is its Ethernet, so no mobile data is asked for, and the
// data registration says so. A request that isn't here is answered with REQUEST_NOT_SUPPORTED, never left waiting.

import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public final class SimeeRadio {
    /** `RadioError`. */
    private static final int NONE = 0, GENERIC_FAILURE = 2, NOT_SUPPORTED = 6, SIM_ABSENT = 11, NO_NETWORK = 63;
    /** `RadioTechnology`: what the modem registers with. */
    private static final int LTE = 14;
    /** A measurement that isn't there. */
    private static final int UNKNOWN = Integer.MAX_VALUE;
    private static final int VERSION = 3;
    private static final String USIM = "A0000000871002FF86FFFF89FFFFFFFF";

    /** Writes the arguments of an answer or an indication. */
    private interface Body {
        void write(Parcel p);
    }

    /** One interface: its requests and answers in the order of their transactions, as the frozen version 3 has them. */
    private static final class Service extends Binder {
        final String name, instance;
        final List<String> requests, responses;
        IBinder response, indication;

        Service(String area, String type, String requests, String responses) {
            name = "android.hardware.radio." + area + "." + type;
            instance = name + (area.equals("config") ? "/default" : "/slot1");
            this.requests = Arrays.asList(requests.split(" "));
            this.responses = Arrays.asList(responses.split(" "));
            attachInterface(null, name);
        }

        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
            if (code == FIRST_CALL_TRANSACTION + 0xfffffe) { // getInterfaceVersion
                data.enforceInterface(name);
                reply.writeNoException();
                reply.writeInt(VERSION);
                return true;
            }
            if (code == FIRST_CALL_TRANSACTION + 0xfffffd) { // getInterfaceHash, which no one compares
                data.enforceInterface(name);
                reply.writeNoException();
                reply.writeString("notfrozen");
                return true;
            }
            if (code < FIRST_CALL_TRANSACTION || code > requests.size()) return super.onTransact(code, data, reply, flags);
            data.enforceInterface(name);
            String request = requests.get(code - FIRST_CALL_TRANSACTION);
            if (request.equals("setResponseFunctions")) {
                IBinder to = data.readStrongBinder(), about = data.readStrongBinder();
                work(() -> connected(this, to, about));
            } else if (!request.equals("responseAcknowledgement")) {
                int serial = data.readInt();
                // The arguments are gone once this returns.
                Parcel args = Parcel.obtain();
                args.appendFrom(data, data.dataPosition(), data.dataAvail());
                args.setDataPosition(0);
                work(() -> {
                    try {
                        request(this, request, serial, args);
                    } catch (RuntimeException e) {
                        log(request + ": " + e);
                        answer(this, request, serial, GENERIC_FAILURE, null);
                    } finally {
                        args.recycle();
                    }
                });
            }
            return true;
        }
    }

    private static final Service CONFIG = new Service("config", "IRadioConfig",
            "getHalDeviceCapabilities getNumOfLiveModems getPhoneCapability getSimSlotsStatus setNumOfLiveModems "
                    + "setPreferredDataModem setResponseFunctions setSimSlotsMapping getSimultaneousCallingSupport",
            "getHalDeviceCapabilities getNumOfLiveModems getPhoneCapability getSimSlotsStatus setNumOfLiveModems "
                    + "setPreferredDataModem setSimSlotsMapping getSimultaneousCallingSupport");
    private static final Service MODEM = new Service("modem", "IRadioModem",
            "enableModem getBasebandVersion getDeviceIdentity getHardwareConfig getModemActivityInfo "
                    + "getModemStackStatus getRadioCapability nvReadItem nvResetConfig nvWriteCdmaPrl nvWriteItem "
                    + "requestShutdown responseAcknowledgement sendDeviceState setRadioCapability setRadioPower "
                    + "setResponseFunctions getImei",
            "acknowledgeRequest enableModem getBasebandVersion getDeviceIdentity getHardwareConfig "
                    + "getModemActivityInfo getModemStackStatus getRadioCapability nvReadItem nvResetConfig nvWriteCdmaPrl "
                    + "nvWriteItem requestShutdown sendDeviceState setRadioCapability setRadioPower getImei");
    private static final Service NETWORK = new Service("network", "IRadioNetwork",
            "getAllowedNetworkTypesBitmap getAvailableBandModes getAvailableNetworks getBarringInfo "
                    + "getCdmaRoamingPreference getCellInfoList getDataRegistrationState getImsRegistrationState "
                    + "getNetworkSelectionMode getOperator getSignalStrength getSystemSelectionChannels getVoiceRadioTechnology "
                    + "getVoiceRegistrationState isNrDualConnectivityEnabled responseAcknowledgement "
                    + "setAllowedNetworkTypesBitmap setBandMode setBarringPassword setCdmaRoamingPreference setCellInfoListRate "
                    + "setIndicationFilter setLinkCapacityReportingCriteria setLocationUpdates setNetworkSelectionModeAutomatic "
                    + "setNetworkSelectionModeManual setNrDualConnectivityState setResponseFunctions "
                    + "setSignalStrengthReportingCriteria setSuppServiceNotifications setSystemSelectionChannels "
                    + "startNetworkScan stopNetworkScan supplyNetworkDepersonalization setUsageSetting getUsageSetting "
                    + "setEmergencyMode triggerEmergencyNetworkScan cancelEmergencyNetworkScan exitEmergencyMode "
                    + "setNullCipherAndIntegrityEnabled isNullCipherAndIntegrityEnabled isN1ModeEnabled setN1ModeEnabled "
                    + "isCellularIdentifierTransparencyEnabled setCellularIdentifierTransparencyEnabled "
                    + "setSecurityAlgorithmsUpdatedEnabled isSecurityAlgorithmsUpdatedEnabled",
            "acknowledgeRequest getAllowedNetworkTypesBitmap getAvailableBandModes getAvailableNetworks "
                    + "getBarringInfo getCdmaRoamingPreference getCellInfoList getDataRegistrationState getImsRegistrationState "
                    + "getNetworkSelectionMode getOperator getSignalStrength getSystemSelectionChannels getVoiceRadioTechnology "
                    + "getVoiceRegistrationState isNrDualConnectivityEnabled setAllowedNetworkTypesBitmap setBandMode "
                    + "setBarringPassword setCdmaRoamingPreference setCellInfoListRate setIndicationFilter "
                    + "setLinkCapacityReportingCriteria setLocationUpdates setNetworkSelectionModeAutomatic "
                    + "setNetworkSelectionModeManual setNrDualConnectivityState setSignalStrengthReportingCriteria "
                    + "setSuppServiceNotifications setSystemSelectionChannels startNetworkScan stopNetworkScan "
                    + "supplyNetworkDepersonalization setUsageSetting getUsageSetting setEmergencyMode "
                    + "triggerEmergencyNetworkScan exitEmergencyMode cancelEmergencyNetworkScan "
                    + "setNullCipherAndIntegrityEnabled isNullCipherAndIntegrityEnabled isN1ModeEnabled setN1ModeEnabled "
                    + "isCellularIdentifierTransparencyEnabled setCellularIdentifierTransparencyEnabled "
                    + "setSecurityAlgorithmsUpdatedEnabled isSecurityAlgorithmsUpdatedEnabled");
    private static final Service SIM = new Service("sim", "IRadioSim",
            "areUiccApplicationsEnabled changeIccPin2ForApp changeIccPinForApp enableUiccApplications "
                    + "getAllowedCarriers getCdmaSubscription getCdmaSubscriptionSource getFacilityLockForApp getIccCardStatus "
                    + "getImsiForApp getSimPhonebookCapacity getSimPhonebookRecords iccCloseLogicalChannel iccIoForApp "
                    + "iccOpenLogicalChannel iccTransmitApduBasicChannel iccTransmitApduLogicalChannel "
                    + "reportStkServiceIsRunning requestIccSimAuthentication responseAcknowledgement sendEnvelope "
                    + "sendEnvelopeWithStatus sendTerminalResponseToSim setAllowedCarriers setCarrierInfoForImsiEncryption "
                    + "setCdmaSubscriptionSource setFacilityLockForApp setResponseFunctions setSimCardPower setUiccSubscription "
                    + "supplyIccPin2ForApp supplyIccPinForApp supplyIccPuk2ForApp supplyIccPukForApp supplySimDepersonalization "
                    + "updateSimPhonebookRecords iccCloseLogicalChannelWithSessionInfo",
            "acknowledgeRequest areUiccApplicationsEnabled changeIccPin2ForApp changeIccPinForApp "
                    + "enableUiccApplications getAllowedCarriers getCdmaSubscription getCdmaSubscriptionSource "
                    + "getFacilityLockForApp getIccCardStatus getImsiForApp getSimPhonebookCapacity getSimPhonebookRecords "
                    + "iccCloseLogicalChannel iccIoForApp iccOpenLogicalChannel iccTransmitApduBasicChannel "
                    + "iccTransmitApduLogicalChannel reportStkServiceIsRunning requestIccSimAuthentication sendEnvelope "
                    + "sendEnvelopeWithStatus sendTerminalResponseToSim setAllowedCarriers setCarrierInfoForImsiEncryption "
                    + "setCdmaSubscriptionSource setFacilityLockForApp setSimCardPower setUiccSubscription supplyIccPin2ForApp "
                    + "supplyIccPinForApp supplyIccPuk2ForApp supplyIccPukForApp supplySimDepersonalization "
                    + "updateSimPhonebookRecords iccCloseLogicalChannelWithSessionInfo");
    private static final Service VOICE = new Service("voice", "IRadioVoice",
            "acceptCall cancelPendingUssd conference dial emergencyDial exitEmergencyCallbackMode "
                    + "explicitCallTransfer getCallForwardStatus getCallWaiting getClip getClir getCurrentCalls "
                    + "getLastCallFailCause getMute getPreferredVoicePrivacy getTtyMode handleStkCallSetupRequestFromSim hangup "
                    + "hangupForegroundResumeBackground hangupWaitingOrBackground isVoNrEnabled rejectCall "
                    + "responseAcknowledgement sendBurstDtmf sendCdmaFeatureCode sendDtmf sendUssd separateConnection "
                    + "setCallForward setCallWaiting setClir setMute setPreferredVoicePrivacy setResponseFunctions setTtyMode "
                    + "setVoNrEnabled startDtmf stopDtmf switchWaitingOrHoldingAndActive",
            "acceptCall acknowledgeRequest cancelPendingUssd conference dial emergencyDial exitEmergencyCallbackMode "
                    + "explicitCallTransfer getCallForwardStatus getCallWaiting getClip getClir getCurrentCalls "
                    + "getLastCallFailCause getMute getPreferredVoicePrivacy getTtyMode handleStkCallSetupRequestFromSim "
                    + "hangupConnection hangupForegroundResumeBackground hangupWaitingOrBackground isVoNrEnabled rejectCall "
                    + "sendBurstDtmf sendCdmaFeatureCode sendDtmf sendUssd separateConnection setCallForward setCallWaiting "
                    + "setClir setMute setPreferredVoicePrivacy setTtyMode setVoNrEnabled startDtmf stopDtmf "
                    + "switchWaitingOrHoldingAndActive");
    private static final Service MESSAGING = new Service("messaging", "IRadioMessaging",
            "acknowledgeIncomingGsmSmsWithPdu acknowledgeLastIncomingCdmaSms acknowledgeLastIncomingGsmSms "
                    + "deleteSmsOnRuim deleteSmsOnSim getCdmaBroadcastConfig getGsmBroadcastConfig getSmscAddress "
                    + "reportSmsMemoryStatus responseAcknowledgement sendCdmaSms sendCdmaSmsExpectMore sendImsSms sendSms "
                    + "sendSmsExpectMore setCdmaBroadcastActivation setCdmaBroadcastConfig setGsmBroadcastActivation "
                    + "setGsmBroadcastConfig setResponseFunctions setSmscAddress writeSmsToRuim writeSmsToSim",
            "acknowledgeIncomingGsmSmsWithPdu acknowledgeLastIncomingCdmaSms acknowledgeLastIncomingGsmSms "
                    + "acknowledgeRequest deleteSmsOnRuim deleteSmsOnSim getCdmaBroadcastConfig getGsmBroadcastConfig "
                    + "getSmscAddress reportSmsMemoryStatus sendCdmaSmsExpectMore sendCdmaSms sendImsSms sendSmsExpectMore "
                    + "sendSms setCdmaBroadcastActivation setCdmaBroadcastConfig setGsmBroadcastActivation "
                    + "setGsmBroadcastConfig setSmscAddress writeSmsToRuim writeSmsToSim");

    /** Requests that change nothing here and succeed. */
    private static final List<String> ACCEPTED = Arrays.asList(
            ("sendDeviceState setIndicationFilter setSignalStrengthReportingCriteria setLinkCapacityReportingCriteria"
                    + " setLocationUpdates setCellInfoListRate setSuppServiceNotifications setNetworkSelectionModeAutomatic"
                    + " reportStkServiceIsRunning setUiccSubscription enableUiccApplications reportSmsMemoryStatus"
                    + " setGsmBroadcastConfig setGsmBroadcastActivation enableModem setNumOfLiveModems setPreferredDataModem"
                    + " setSimSlotsMapping sendDtmf startDtmf stopDtmf sendBurstDtmf setTtyMode exitEmergencyCallbackMode").split(" "));

    /** One request at a time, in the order they came, as the modem takes them. */
    private static final ExecutorService WORK = Executors.newSingleThreadExecutor();
    private static Modem modem;
    private static int allowedNetworks = -1;
    /**
     * Android's list of its packaged modules (APEXes), held for as long as this runs, which has nothing to do with the
     * radio. Without a user, `apexd` ends after the boot, and the next one finds its modules by their loop devices, which
     * a container hasn't got: a framework that starts again would have no permission controller, and crash for ever.
     */
    private static IBinder modules;

    public static void main(String[] args) throws Exception {
        modem = new Modem(args[0]);
        for (String init : new String[] {"ATE0Q0V1", "AT+CMEE=1", "AT+CREG=2", "AT+CGREG=2", "AT+CMGF=0"}) modem.ask(init);
        // Neither is in the SDK. A service that a manifest declares has to say that it is stable.
        java.lang.reflect.Method stable = Binder.class.getDeclaredMethod("markVintfStability");
        stable.setAccessible(true);
        java.lang.reflect.Method add = Class.forName("android.os.ServiceManager").getMethod("addService", String.class, IBinder.class);
        for (Service s : new Service[] {CONFIG, MODEM, NETWORK, SIM, VOICE, MESSAGING}) {
            stable.invoke(s);
            add.invoke(null, s.instance, s);
        }
        modules = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "apexservice");
        if (modules == null) log("no apexd: the framework can't start a second time");
        // Without the modem there is nothing to answer with: init starts the next one.
        modem.reader.join();
        System.exit(1);
    }

    private static void log(String what) {
        System.err.println("simee-radio: " + what);
    }

    private static void work(Runnable r) {
        WORK.execute(r);
    }

    // ---- the modem ---------------------------------------------------------------------------

    private static final class Modem {
        final Thread reader;
        private final OutputStream out;
        /** The lines of the command that is waiting, null when none is. */
        private List<String> lines;
        private String waiting, result;
        private boolean message;

        Modem(String path) throws IOException {
            LocalSocket socket = new LocalSocket();
            socket.connect(new LocalSocketAddress(path, LocalSocketAddress.Namespace.FILESYSTEM));
            out = socket.getOutputStream();
            InputStream in = new java.io.BufferedInputStream(socket.getInputStream());
            reader = new Thread(() -> {
                StringBuilder line = new StringBuilder();
                try {
                    for (int b; (b = in.read()) >= 0; ) {
                        if (b != '\r') {
                            line.append((char) b);
                        } else {
                            String l = line.toString().trim();
                            line.setLength(0);
                            if (!l.isEmpty()) arrived(l);
                        }
                    }
                } catch (IOException e) {
                    log("the modem is gone: " + e);
                }
            }, "modem");
            reader.setDaemon(true);
            reader.start();
        }

        private synchronized void arrived(String l) {
            if (message) {
                message = false;
                byte[] pdu = unhex(l);
                work(() -> indicate(MESSAGING, 4, p -> p.writeByteArray(pdu))); // newSms
            } else if (l.startsWith("+CMT:")) {
                message = true;
            } else if (l.equals("RING")) {
                work(() -> indicate(VOICE, 2, p -> { })); // callStateChanged
            } else if (lines != null && (l.equals("OK") || l.equals(">") || l.equals("ERROR") || l.startsWith("+CME ERROR") || l.startsWith("+CMS ERROR"))) {
                result = l;
                notifyAll();
            } else if (unsolicited(l, "+CREG") || unsolicited(l, "+CGREG") || unsolicited(l, "+CEREG")) {
                work(() -> indicate(NETWORK, 9, p -> { })); // networkStateChanged
            } else if (unsolicited(l, "+CSQ")) {
                work(() -> indicate(NETWORK, 6, p -> signal(p, l))); // currentSignalStrength
            } else if (lines != null && !l.startsWith("%CTZV") && !unsolicited(l, "+CFUN")) {
                lines.add(l);
            }
        }

        /** Whether `l` is the modem's own news and not what the command that is waiting asked for. */
        private boolean unsolicited(String l, String name) {
            return l.startsWith(name + ":") && (lines == null || !waiting.equals("AT" + name) && !waiting.equals("AT" + name + "?"));
        }

        /** The lines `command` is answered with, or null when it fails. */
        synchronized List<String> ask(String command) {
            return send(command, command + "\r");
        }

        private List<String> send(String command, String bytes) {
            lines = new ArrayList<>();
            waiting = command;
            result = null;
            try {
                out.write(bytes.getBytes(StandardCharsets.US_ASCII));
                long until = System.nanoTime() + 5_000_000_000L;
                while (result == null) {
                    long left = (until - System.nanoTime()) / 1_000_000;
                    if (left <= 0) throw new IOException("no answer");
                    wait(left);
                }
                return result.equals("OK") || result.equals(">") ? lines : null;
            } catch (IOException | InterruptedException e) {
                log(command + ": " + e);
                return null;
            } finally {
                lines = null;
            }
        }

        /** The reference of the message sent, or -1. */
        synchronized int sms(String smsc, String pdu) {
            if (send("AT+CMGS", "AT+CMGS=" + pdu.length() / 2 + "\r") == null) return -1;
            List<String> sent = send("AT+CMGS", smsc + pdu + "\u001a");
            return sent == null || sent.isEmpty() ? -1 : Integer.parseInt(value(sent.get(0)));
        }

        /** The first line of an answer without its command's name, or null. */
        String one(String command) {
            List<String> l = ask(command);
            return l == null || l.isEmpty() ? null : value(l.get(0));
        }
    }

    private static String value(String line) {
        return line.startsWith("+") && line.contains(": ") ? line.substring(line.indexOf(": ") + 2) : line;
    }

    private static byte[] unhex(String s) {
        byte[] b = new byte[s.length() / 2];
        for (int i = 0; i < b.length; i++) b[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        return b;
    }

    // ---- parcels -----------------------------------------------------------------------------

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

    private static void bool(Parcel p, boolean b) {
        p.writeInt(b ? 1 : 0);
    }

    private static void ints(Parcel p, int... values) {
        for (int v : values) p.writeInt(v);
    }

    private static void strings(Parcel p, String... values) {
        for (String v : values) p.writeString(v == null ? "" : v);
    }

    /** A union that holds nothing. */
    private static void nothing(Parcel p) {
        ints(p, 1, 0, 0);
    }

    private static void call(Service s, IBinder to, String type, int code, Body body) {
        if (to == null) return;
        Parcel p = Parcel.obtain();
        try {
            p.writeInterfaceToken(s.name + type);
            body.write(p);
            to.transact(code, p, null, IBinder.FLAG_ONEWAY);
        } catch (RemoteException e) {
            // The phone's process ended; its next one connects again.
            s.response = s.indication = null;
        } finally {
            p.recycle();
        }
    }

    private static void indicate(Service s, int code, Body body) {
        call(s, s.indication, "Indication", code, p -> {
            p.writeInt(0); // UNSOLICITED
            body.write(p);
        });
    }

    /** Answers a request; `body` null writes what an answer without a value needs to be read. */
    private static void answer(Service s, String request, int serial, int error, Body body) {
        int code = s.responses.indexOf(request.equals("hangup") ? "hangupConnection" : request) + 1;
        if (code == 0) return;
        call(s, s.response, "Response", code, p -> {
            object(p, info -> ints(info, 0, serial, error));
            if (body != null) body.write(p); else empty(p, request);
        });
    }

    /** The framework reads an answer's value before it looks at the error, and an object that isn't there throws. */
    private static void empty(Parcel p, String request) {
        switch (request) {
            case "getAvailableNetworks": case "getAvailableBandModes": case "getCellInfoList": case "getSystemSelectionChannels":
            case "getHardwareConfig": case "getGsmBroadcastConfig": case "getCdmaBroadcastConfig": case "getCallForwardStatus":
            case "getSimSlotsStatus": case "getSimultaneousCallingSupport": case "getCurrentCalls":
                p.writeInt(0);
                break;
            case "getBarringInfo":
                nothing(p);
                p.writeInt(0);
                break;
            case "getAllowedCarriers":
                object(p, c -> ints(c, 0, 0, 0));
                p.writeInt(0);
                break;
            case "iccOpenLogicalChannel":
                ints(p, 0, 0);
                break;
            case "getIccCardStatus":
                card(p, null);
                break;
            case "getSignalStrength":
                signal(p, null);
                break;
            case "setEmergencyMode": case "getSimPhonebookCapacity": case "iccIoForApp": case "iccTransmitApduBasicChannel":
            case "iccTransmitApduLogicalChannel": case "requestIccSimAuthentication": case "sendEnvelopeWithStatus":
            case "getModemActivityInfo": case "getRadioCapability": case "setRadioCapability": case "sendSms": case "sendSmsExpectMore":
            case "sendImsSms": case "sendCdmaSms": case "sendCdmaSmsExpectMore": case "getLastCallFailCause": case "getPhoneCapability":
                object(p, o -> { });
                break;
            default: // numbers and strings read as 0 and null
        }
    }

    /** `CardStatus`, of a card with an application for the network or, without an ICCID, of an empty slot. */
    private static void card(Parcel p, String iccid) {
        object(p, c -> {
            boolean there = iccid != null;
            ints(c, there ? 1 : 0, 0, there ? 0 : -1, -1, -1, there ? 1 : 0);
            if (there) {
                object(c, app -> {
                    ints(app, 2, 5, 2); // a USIM, ready, not locked to a network
                    strings(app, USIM, "");
                    ints(app, 0, 3, 3); // its PINs are off
                });
            }
            strings(c, "", iccid, "");
            object(c, slot -> ints(slot, 0, 0));
            c.writeInt(0);
        });
    }

    /** `SignalStrength` from a `+CSQ` line, or an unknown one. */
    private static void signal(Parcel p, String line) {
        int[] v = new int[12];
        Arrays.fill(v, UNKNOWN);
        if (line != null) {
            String[] f = value(line).split(",");
            for (int i = 0; i < v.length && i < f.length; i++) v[i] = Integer.parseInt(f[i].trim());
        }
        object(p, s -> {
            object(s, o -> ints(o, v[0], v[1], UNKNOWN));
            object(s, o -> ints(o, v[2], v[3]));
            object(s, o -> ints(o, v[4], v[5], v[6]));
            object(s, o -> ints(o, v[7], v[8], v[9], v[10], v[11], UNKNOWN, UNKNOWN));
            object(s, o -> ints(o, UNKNOWN, UNKNOWN, UNKNOWN));
            object(s, o -> ints(o, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN));
            object(s, o -> ints(o, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN, UNKNOWN, 0, UNKNOWN));
        });
    }

    /** `RegStateResult`. */
    private static void registration(Parcel p, int state, String plmn) {
        boolean in = state == 1 || state == 5;
        object(p, r -> {
            ints(r, state, in ? LTE : 0, 0);
            if (in && plmn.length() >= 5) {
                ints(r, 1, 5); // the cell is an LTE one
                object(r, c -> {
                    strings(c, plmn.substring(0, 3), plmn.substring(3));
                    ints(c, 1, 0, 1, UNKNOWN);
                    object(c, o -> {
                        strings(o, "", "", plmn);
                        o.writeInt(0);
                    });
                    ints(c, UNKNOWN, 0, 0, 0);
                });
            } else {
                nothing(r);
            }
            r.writeString(in ? plmn : "");
            nothing(r);
        });
    }

    // ---- requests ----------------------------------------------------------------------------

    private static void connected(Service s, IBinder to, IBinder about) {
        s.response = to;
        s.indication = about;
        if (s == MODEM) {
            indicate(MODEM, 5, p -> { }); // rilConnected
            radioState();
        }
    }

    private static void radioState() {
        boolean on = "1".equals(power());
        indicate(MODEM, 4, p -> p.writeInt(on ? 10 : 0)); // radioStateChanged
    }

    /** `1` when the radio is on. */
    private static String power() {
        return modem.one("AT+CFUN?");
    }

    private static String plmn() {
        modem.ask("AT+COPS=3,2");
        String[] f = split(modem.one("AT+COPS?"));
        return f.length > 2 ? f[2] : "";
    }

    private static String[] split(String fields) {
        return fields == null ? new String[0] : fields.split(",");
    }

    /** Answers with success or failure alone. */
    private static void done(Service s, String request, int serial, boolean ok) {
        answer(s, request, serial, ok ? NONE : GENERIC_FAILURE, null);
    }

    private static void request(Service s, String request, int serial, Parcel args) {
        if (ACCEPTED.contains(request)) {
            done(s, request, serial, true);
            return;
        }
        Body body = null;
        int error = NONE;
        String at = null;
        switch (request) {
            // The device: one modem, one slot.
            case "getHalDeviceCapabilities":
                body = p -> bool(p, false);
                break;
            case "getNumOfLiveModems":
                body = p -> p.writeInt(1);
                break;
            case "getPhoneCapability":
                body = p -> object(p, c -> {
                    ints(c, 1, 1, 0);
                    c.writeByteArray(new byte[] {0});
                    c.writeInt(1);
                });
                break;
            case "getSimSlotsStatus": {
                String iccid = iccid();
                body = p -> {
                    p.writeInt(1);
                    object(p, slot -> {
                        slot.writeInt(iccid == null ? 0 : 1);
                        strings(slot, "", "");
                        slot.writeInt(1);
                        object(slot, port -> {
                            strings(port, iccid);
                            ints(port, 0, 1);
                        });
                        slot.writeInt(0);
                    });
                };
                break;
            }

            // Modem.
            case "getBasebandVersion": {
                String version = modem.one("AT+CGMR");
                body = p -> strings(p, version);
                break;
            }
            case "getDeviceIdentity": {
                String id = modem.one("AT+CGSN=2");
                body = p -> strings(p, id == null ? "" : id.substring(0, 15), id == null ? "" : id.substring(15), "", "");
                break;
            }
            case "getImei": {
                String id = modem.one("AT+CGSN=2");
                if (id == null) {
                    error = GENERIC_FAILURE;
                } else {
                    body = p -> object(p, i -> {
                        i.writeInt(1);
                        strings(i, id.substring(0, 15), id.substring(15));
                    });
                }
                break;
            }
            case "getModemStackStatus":
                body = p -> bool(p, true);
                break;
            case "setRadioPower":
            case "requestShutdown": {
                boolean on = request.equals("setRadioPower") && args.readInt() != 0;
                done(s, request, serial, modem.ask("AT+CFUN=" + (on ? 1 : 0)) != null);
                radioState();
                indicate(SIM, 6, p -> { }); // simStatusChanged
                indicate(NETWORK, 9, p -> { });
                return;
            }

            // Network.
            case "setAllowedNetworkTypesBitmap":
                allowedNetworks = args.readInt();
                break;
            case "getAllowedNetworkTypesBitmap":
                body = p -> p.writeInt(allowedNetworks);
                break;
            case "getVoiceRadioTechnology":
                body = p -> p.writeInt(LTE);
                break;
            case "getNetworkSelectionMode": // automatic
                body = p -> p.writeInt(0);
                break;
            case "getImsRegistrationState":
                body = p -> ints(p, 0, 0);
                break;
            case "getVoiceRegistrationState": {
                String[] f = split(modem.one("AT+CREG?"));
                int state = f.length > 1 && "1".equals(power()) ? Integer.parseInt(f[1]) : 0;
                String plmn = plmn();
                body = p -> registration(p, state, plmn);
                break;
            }
            case "getDataRegistrationState":
                body = p -> registration(p, 0, "");
                break;
            case "getOperator": {
                List<String> names = modem.ask("AT+COPS=3,0;+COPS?;+COPS=3,1;+COPS?;+COPS=3,2;+COPS?");
                if (names == null || names.size() != 3) {
                    body = p -> strings(p, "", "", "");
                } else {
                    body = p -> {
                        for (String n : names) p.writeString(split(value(n))[2]);
                    };
                }
                break;
            }
            case "getSignalStrength": {
                String line = modem.one("AT+CSQ");
                body = p -> signal(p, line);
                break;
            }

            // SIM.
            case "getIccCardStatus": {
                String iccid = iccid();
                body = p -> card(p, iccid);
                break;
            }
            case "getImsiForApp": {
                String imsi = modem.one("AT+CIMI");
                if (imsi == null) error = SIM_ABSENT;
                body = p -> strings(p, imsi);
                break;
            }
            case "areUiccApplicationsEnabled":
                body = p -> bool(p, true);
                break;
            case "getFacilityLockForApp":
                body = p -> p.writeInt(0);
                break;
            case "iccIoForApp": {
                object(args);
                int command = args.readInt(), file = args.readInt();
                args.readString(); // the path: a file's number is enough here
                int p1 = args.readInt(), p2 = args.readInt(), p3 = args.readInt();
                String data = args.readString();
                String[] f = split(modem.one("AT+CRSM=" + command + "," + file + "," + p1 + "," + p2 + "," + p3
                        + (data == null || data.isEmpty() ? "" : "," + data)));
                if (f.length < 2) {
                    error = SIM_ABSENT;
                } else {
                    body = p -> object(p, r -> {
                        ints(r, Integer.parseInt(f[0]), Integer.parseInt(f[1]));
                        strings(r, f.length > 2 ? f[2] : "");
                    });
                }
                break;
            }

            // Calls.
            case "getCurrentCalls": {
                List<String> lines = modem.ask("AT+CLCC");
                List<String[]> calls = new ArrayList<>();
                for (String l : lines == null ? Collections.<String>emptyList() : lines) {
                    if (l.startsWith("+CLCC:")) calls.add(split(value(l)));
                }
                body = p -> {
                    p.writeInt(calls.size());
                    for (String[] f : calls) {
                        object(p, c -> {
                            ints(c, Integer.parseInt(f[2]), Integer.parseInt(f[0]), Integer.parseInt(f[6]), Integer.parseInt(f[4]),
                                    Integer.parseInt(f[1]), 0, 1, 0);
                            c.writeString(f[5]);
                            c.writeInt(0);
                            c.writeString("");
                            ints(c, 0, 0, 0);
                            c.writeString("");
                        });
                    }
                };
                break;
            }
            case "dial":
            case "emergencyDial":
                object(args);
                String number = args.readString();
                int clir = args.readInt();
                at = "ATD" + number + (clir == 1 ? "I" : clir == 2 ? "i" : "") + ";";
                break;
            case "acceptCall":
                at = "ATA";
                break;
            case "rejectCall":
                at = "ATH";
                break;
            case "hangup":
                at = "AT+CHLD=1" + args.readInt();
                break;
            case "hangupWaitingOrBackground":
                at = "AT+CHLD=0";
                break;
            case "hangupForegroundResumeBackground":
                at = "AT+CHLD=1";
                break;
            case "switchWaitingOrHoldingAndActive":
                at = "AT+CHLD=2";
                break;
            case "conference":
                at = "AT+CHLD=3";
                break;
            case "explicitCallTransfer":
                at = "AT+CHLD=4";
                break;
            case "separateConnection":
                at = "AT+CHLD=2" + args.readInt();
                break;
            case "setMute":
                at = "AT+CMUT=" + args.readInt();
                break;
            case "getMute": {
                String mute = modem.one("AT+CMUT?");
                body = p -> bool(p, "1".equals(mute));
                break;
            }
            case "getLastCallFailCause":
                body = p -> object(p, c -> {
                    c.writeInt(16); // NORMAL
                    c.writeString("");
                });
                break;
            case "getClip":
                body = p -> p.writeInt(1);
                break;
            case "getClir": {
                String[] f = split(modem.one("AT+CLIR?"));
                body = p -> ints(p, f.length > 0 ? Integer.parseInt(f[0]) : 0, f.length > 1 ? Integer.parseInt(f[1]) : 0);
                break;
            }
            case "setClir":
                at = "AT+CLIR=" + args.readInt();
                break;
            case "getCallWaiting": {
                String[] f = split(modem.one("AT+CCWA=1,2,1"));
                body = p -> ints(p, f.length > 0 ? Integer.parseInt(f[0]) : 0, 1);
                break;
            }
            case "setCallWaiting":
                at = "AT+CCWA=1," + args.readInt() + "," + args.readInt();
                break;

            // Messages.
            case "sendSms":
            case "sendSmsExpectMore": {
                object(args);
                String smsc = args.readString(), pdu = args.readString();
                int reference = "1".equals(power()) ? modem.sms(smsc == null || smsc.isEmpty() ? "00" : smsc, pdu) : -1;
                if (reference < 0) error = NO_NETWORK;
                body = p -> object(p, r -> {
                    r.writeInt(Math.max(reference, 0));
                    r.writeString("");
                    r.writeInt(-1);
                });
                break;
            }
            case "acknowledgeLastIncomingGsmSms":
                at = "AT+CNMA=" + (args.readInt() != 0 ? 1 : 2);
                break;
            case "getSmscAddress": {
                String smsc = modem.one("AT+CSCA?");
                body = p -> strings(p, smsc);
                break;
            }
            default:
                error = NOT_SUPPORTED;
        }
        if (at != null) {
            done(s, request, serial, modem.ask(at) != null);
        } else {
            answer(s, request, serial, error, body);
        }
    }

    /** Steps over a parcelable's mark and size. */
    private static void object(Parcel args) {
        if (args.readInt() == 0) throw new IllegalArgumentException("nothing in the request");
        args.readInt();
    }

    private static String iccid() {
        return "READY".equals(modem.one("AT+CPIN?")) ? modem.one("AT+CICCID") : null;
    }
}
