package dev.jasonpearson.automobile.prototype.appshell

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.ParcelUuid
import android.util.Log
import androidx.core.content.ContextCompat
import dev.jasonpearson.automobile.protocol.PrototypeBleUuid
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private const val TAG = "PrototypeBle"

/** The descriptor a central writes to have a characteristic notify it. */
private val CLIENT_CONFIGURATION: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")

private fun full(uuid: String): UUID =
  UUID.fromString(
    if (uuid.length == 4) "0000$uuid-0000-1000-8000-00805f9b34fb" else uuid,
  )

private fun short(uuid: UUID): String = PrototypeBleUuid.canonical(uuid.toString())

/**
 * [BleStack] on `BluetoothLeScanner` and `BluetoothGatt` (#4095). Android 12 and later only: before
 * it the radio needs other permissions, which a stamped app doesn't declare. [AppShellBleRadio]
 * checks [granted] before it calls, and takes a [SecurityException] as the permission gone.
 */
@SuppressLint("MissingPermission", "NewApi")
internal class AndroidBleStack(context: Context) : BleStack {
  private val context = context.applicationContext
  private val adapter: BluetoothAdapter? =
    this.context.getSystemService(BluetoothManager::class.java)?.adapter
  // A scanned device carries its address type, which an address alone doesn't.
  private val seen = ConcurrentHashMap<String, BluetoothDevice>()
  private val permissions =
    listOf(Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT)

  override val supported: Boolean by lazy {
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
      adapter != null &&
      this.context.packageManager.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE) &&
      declared()
  }

  override val enabled: Boolean
    get() = adapter?.isEnabled == true

  override val granted: Boolean
    get() = permissions.all {
      context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED
    }

  private fun declared(): Boolean {
    val asked =
      context.packageManager
        .getPackageInfo(context.packageName, PackageManager.GET_PERMISSIONS)
        .requestedPermissions
        .orEmpty()
    return permissions.all { it in asked }
  }

  override fun watchAdapter(changed: () -> Unit): AutoCloseable {
    val receiver =
      object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
          val state = intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR)
          if (state == BluetoothAdapter.STATE_ON || state == BluetoothAdapter.STATE_OFF) changed()
        }
      }
    ContextCompat.registerReceiver(
      context,
      receiver,
      IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED),
      ContextCompat.RECEIVER_NOT_EXPORTED,
    )
    return AutoCloseable { context.unregisterReceiver(receiver) }
  }

  override fun scan(
    services: List<String>,
    found: (BleFound) -> Unit,
    failed: () -> Unit,
  ): AutoCloseable? {
    val scanner = adapter?.bluetoothLeScanner ?: return null
    val callback =
      object : ScanCallback() {
        override fun onScanResult(callbackType: Int, result: ScanResult) {
          val device = result.device
          seen[device.address] = device
          val record = result.scanRecord
          found(
            BleFound(
              device.address,
              record?.deviceName.orEmpty(),
              result.rssi,
              result.isConnectable,
              record?.serviceUuids.orEmpty().map { short(it.uuid) },
            ),
          )
        }

        override fun onScanFailed(errorCode: Int) {
          Log.w(TAG, "Scan failed: $errorCode")
          failed()
        }
      }
    // Any of the services matches, as a filter list does.
    val filters = services.map { ScanFilter.Builder().setServiceUuid(ParcelUuid(full(it))).build() }
    val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
    scanner.startScan(filters.ifEmpty { null }, settings, callback)
    return AutoCloseable {
      try {
        scanner.stopScan(callback)
      } catch (gone: IllegalStateException) {
        Log.w(TAG, "The adapter turned off during a scan", gone)
      } catch (revoked: SecurityException) {
        Log.w(TAG, "Permission revoked during a scan", revoked)
      }
    }
  }

  override fun open(device: String, listener: (BleLinkEvent) -> Unit): BleLink? {
    val remote =
      seen[device]
        ?: if (BluetoothAdapter.checkBluetoothAddress(device)) adapter?.getRemoteDevice(device)
        else null
    remote ?: return null
    val link = Gatt(remote, listener)
    return if (link.connect()) link else null
  }

  private inner class Gatt(
    private val device: BluetoothDevice,
    private val listener: (BleLinkEvent) -> Unit,
  ) : BleLink {
    private var gatt: BluetoothGatt? = null

    @Volatile
    override var mtu = DEFAULT_MTU
      private set

    override val name: String
      get() = device.name.orEmpty()

    fun connect(): Boolean {
      gatt = device.connectGatt(context, false, callback, BluetoothDevice.TRANSPORT_LE)
      return gatt != null
    }

    override fun requestMtu() = gatt?.requestMtu(MAX_MTU) == true

    override fun discover() = gatt?.discoverServices() == true

    override fun services(): List<BleRemoteService> =
      gatt?.services.orEmpty().map { service ->
        BleRemoteService(
          short(service.uuid),
          service.characteristics.map {
            BleRemoteCharacteristic(short(it.uuid), properties(it.properties))
          },
        )
      }

    private fun characteristic(service: String, characteristic: String) =
      gatt
        ?.services
        ?.filter { it.uuid == full(service) }
        ?.firstNotNullOfOrNull { it.getCharacteristic(full(characteristic)) }

    override fun read(service: String, characteristic: String): Boolean {
      val target = characteristic(service, characteristic) ?: return false
      return gatt?.readCharacteristic(target) == true
    }

    @Suppress("DEPRECATION") // The only calls before Android 13.
    override fun write(
      service: String,
      characteristic: String,
      value: ByteArray,
      response: Boolean,
    ): Boolean {
      val open = gatt ?: return false
      val target = characteristic(service, characteristic) ?: return false
      val type =
        if (response) BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
        else BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU)
        return open.writeCharacteristic(target, value, type) == BluetoothStatusCodes.SUCCESS
      target.writeType = type
      target.value = value
      return open.writeCharacteristic(target)
    }

    @Suppress("DEPRECATION")
    override fun notify(
      service: String,
      characteristic: String,
      on: Boolean,
      indicate: Boolean,
    ): Boolean {
      val open = gatt ?: return false
      val target = characteristic(service, characteristic) ?: return false
      if (!open.setCharacteristicNotification(target, on)) return false
      val descriptor = target.getDescriptor(CLIENT_CONFIGURATION) ?: return false
      val value =
        when {
          !on -> BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE
          indicate -> BluetoothGattDescriptor.ENABLE_INDICATION_VALUE
          else -> BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
        }
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU)
        return open.writeDescriptor(descriptor, value) == BluetoothStatusCodes.SUCCESS
      descriptor.value = value
      return open.writeDescriptor(descriptor)
    }

    override fun close() {
      val open = gatt ?: return
      gatt = null
      try {
        open.disconnect()
        open.close()
      } catch (revoked: SecurityException) {
        Log.w(TAG, "Permission revoked with a link open", revoked)
      }
    }

    private fun done(operation: BleOperation, status: Int, value: ByteArray = ByteArray(0)) =
      listener(BleLinkEvent.Done(operation, status == BluetoothGatt.GATT_SUCCESS, value))

    private fun changed(characteristic: BluetoothGattCharacteristic, value: ByteArray) =
      listener(
        BleLinkEvent.Changed(
          short(characteristic.service.uuid),
          short(characteristic.uuid),
          value,
        ),
      )

    @Suppress("DEPRECATION") // Android 13 calls the overloads with the value; before it, these.
    private val callback =
      object : BluetoothGattCallback() {
        override fun onConnectionStateChange(gatt: BluetoothGatt, status: Int, newState: Int) {
          if (newState == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS)
            listener(BleLinkEvent.Connected)
          else if (newState != BluetoothProfile.STATE_CONNECTING)
            listener(BleLinkEvent.Disconnected)
        }

        override fun onMtuChanged(gatt: BluetoothGatt, mtu: Int, status: Int) {
          if (status == BluetoothGatt.GATT_SUCCESS) this@Gatt.mtu = mtu
          done(BleOperation.MTU, status)
        }

        override fun onServicesDiscovered(gatt: BluetoothGatt, status: Int) {
          done(BleOperation.DISCOVER, status)
        }

        override fun onCharacteristicRead(
          gatt: BluetoothGatt,
          characteristic: BluetoothGattCharacteristic,
          value: ByteArray,
          status: Int,
        ) {
          done(BleOperation.READ, status, value)
        }

        @Deprecated("Deprecated in Java")
        override fun onCharacteristicRead(
          gatt: BluetoothGatt,
          characteristic: BluetoothGattCharacteristic,
          status: Int,
        ) {
          done(BleOperation.READ, status, characteristic.value ?: ByteArray(0))
        }

        override fun onCharacteristicWrite(
          gatt: BluetoothGatt,
          characteristic: BluetoothGattCharacteristic,
          status: Int,
        ) {
          done(BleOperation.WRITE, status)
        }

        override fun onDescriptorWrite(
          gatt: BluetoothGatt,
          descriptor: BluetoothGattDescriptor,
          status: Int,
        ) {
          done(BleOperation.NOTIFY, status)
        }

        override fun onCharacteristicChanged(
          gatt: BluetoothGatt,
          characteristic: BluetoothGattCharacteristic,
          value: ByteArray,
        ) {
          changed(characteristic, value)
        }

        @Deprecated("Deprecated in Java")
        override fun onCharacteristicChanged(
          gatt: BluetoothGatt,
          characteristic: BluetoothGattCharacteristic,
        ) {
          changed(characteristic, characteristic.value ?: return)
        }
      }
  }

  private fun properties(bits: Int): List<String> =
    listOf(
        "read" to BluetoothGattCharacteristic.PROPERTY_READ,
        "write" to BluetoothGattCharacteristic.PROPERTY_WRITE,
        "write_no_response" to BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE,
        "notify" to BluetoothGattCharacteristic.PROPERTY_NOTIFY,
        "indicate" to BluetoothGattCharacteristic.PROPERTY_INDICATE,
      )
      .filter { (_, bit) -> bits and bit != 0 }
      .map { it.first }

  private companion object {
    const val DEFAULT_MTU = 23
    const val MAX_MTU = 517
  }
}
