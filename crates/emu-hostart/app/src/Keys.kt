// Android's key storage, which the provider "AndroidKeyStore" keeps an app's keys in: the service behind it, with the
// keys in this process's memory. They last as long as the run, and none is the Mac's own. The image's crypto library
// does the work; what a key may be used for is checked here, with the errors of KeyMint and keystore2.
package simee.host

import android.hardware.security.keymint.Algorithm
import android.hardware.security.keymint.BlockMode
import android.hardware.security.keymint.Digest
import android.hardware.security.keymint.EcCurve
import android.hardware.security.keymint.ErrorCode
import android.hardware.security.keymint.KeyOrigin
import android.hardware.security.keymint.KeyParameter
import android.hardware.security.keymint.KeyParameterValue
import android.hardware.security.keymint.KeyPurpose
import android.hardware.security.keymint.PaddingMode
import android.hardware.security.keymint.SecurityLevel
import android.hardware.security.keymint.Tag
import android.os.ServiceSpecificException
import android.system.keystore2.Authorization
import android.system.keystore2.CreateOperationResponse
import android.system.keystore2.Domain
import android.system.keystore2.IKeystoreOperation
import android.system.keystore2.IKeystoreSecurityLevel
import android.system.keystore2.KeyDescriptor
import android.system.keystore2.KeyEntryResponse
import android.system.keystore2.KeyMetadata
import android.system.keystore2.KeyParameters
import android.system.keystore2.ResponseCode
import java.io.ByteArrayOutputStream
import java.math.BigInteger
import java.security.GeneralSecurityException
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.PrivateKey
import java.security.Provider
import java.security.SecureRandom
import java.security.Security
import java.security.Signature
import java.security.interfaces.ECPrivateKey
import java.security.interfaces.RSAPrivateCrtKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.MGF1ParameterSpec
import java.security.spec.PKCS8EncodedKeySpec
import java.security.spec.RSAKeyGenParameterSpec
import java.security.spec.X509EncodedKeySpec
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.TreeMap
import javax.crypto.AEADBadTagException
import javax.crypto.BadPaddingException
import javax.crypto.Cipher
import javax.crypto.IllegalBlockSizeException
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.OAEPParameterSpec
import javax.crypto.spec.PSource
import javax.crypto.spec.SecretKeySpec

private fun fail(code: Int): Nothing = throw ServiceSpecificException(code)

private fun require(ok: Boolean, code: Int) { if (!ok) fail(code) }

private val DIGESTS = mapOf(Digest.MD5 to "MD5", Digest.SHA1 to "SHA1", Digest.SHA_2_224 to "SHA224", Digest.SHA_2_256 to "SHA256", Digest.SHA_2_384 to "SHA384", Digest.SHA_2_512 to "SHA512")
private val CURVES = mapOf(EcCurve.P_224 to ("secp224r1" to 224), EcCurve.P_256 to ("secp256r1" to 256), EcCurve.P_384 to ("secp384r1" to 384), EcCurve.P_521 to ("secp521r1" to 521))

private fun digest(d: Int) = DIGESTS[d] ?: fail(ErrorCode.UNSUPPORTED_DIGEST)

private val KeyParameter.number: Int
  get() = when (tag) {
    Tag.PURPOSE -> value.keyPurpose
    Tag.ALGORITHM -> value.algorithm
    Tag.BLOCK_MODE -> value.blockMode
    Tag.DIGEST, Tag.RSA_OAEP_MGF_DIGEST -> value.digest
    Tag.PADDING -> value.paddingMode
    Tag.EC_CURVE -> value.ecCurve
    else -> value.integer
  }

private fun parameter(t: Int, v: KeyParameterValue) = KeyParameter().apply { tag = t; value = v }

/** What a key may do, or what is asked of it. */
private class Parameters(val all: List<KeyParameter>) {
  private fun find(tag: Int) = all.find { it.tag == tag }

  operator fun contains(tag: Int) = find(tag) != null
  fun number(tag: Int) = find(tag)?.number
  fun numbers(tag: Int) = all.filter { it.tag == tag }.map { it.number }
  fun bytes(tag: Int): ByteArray? = find(tag)?.value?.blob
  fun long(tag: Int) = find(tag)?.value?.longInteger
  fun date(tag: Int) = find(tag)?.value?.dateTime

  /** The one [asked] for, which has to be among this key's. */
  fun allowed(asked: Parameters, tag: Int, missing: Int, other: Int): Int {
    val it = asked.number(tag) ?: fail(missing)
    require(it in numbers(tag), other)
    return it
  }
}

/** A key, or with neither [secret] nor [private] a certificate the app put there. */
private class Entry(val id: Long, val alias: String, var allowed: Parameters, val secret: ByteArray?, val private: PrivateKey?, var certificate: ByteArray?, var chain: ByteArray?) {
  val made = System.currentTimeMillis()
  val key get() = secret != null || private != null

  /** Known to no secure hardware, which is what `KeyInfo` then says. */
  fun metadata() = KeyMetadata().also { m ->
    m.key = KeyDescriptor().also { it.domain = Domain.KEY_ID; it.nspace = id }
    m.keySecurityLevel = SecurityLevel.SOFTWARE
    m.authorizations = allowed.all.map { p -> Authorization().also { it.securityLevel = SecurityLevel.SOFTWARE; it.keyParameter = p } }.toTypedArray()
    m.certificate = certificate
    m.certificateChain = chain
    m.modificationTimeMs = made
  }
}

/** One use of a key: [aad] for a mode that takes data it only signs, and [spoiled] the error for input that doesn't fit. */
private class Work(val update: (ByteArray) -> ByteArray?, val finish: (ByteArray) -> ByteArray?, val spoiled: Int = ErrorCode.UNKNOWN_ERROR, val aad: ((ByteArray) -> Unit)? = null)

private fun work(c: Cipher, spoiled: Int) = Work({ c.update(it) }, { c.doFinal(it) }, spoiled)

class Keys {
  private val crypto: Provider by lazy { Security.getProvider("AndroidOpenSSL") }
  private val random by lazy { SecureRandom() }
  private val entries = TreeMap<String, Entry>()
  private var last = 0L

  /** `IKeystoreService`'s methods. */
  val answers: Map<String, Answer> = mapOf(
    // This phone has no StrongBox, and what others call the trusted environment is software.
    "getSecurityLevel" to { a ->
      require(a[0] == SecurityLevel.TRUSTED_ENVIRONMENT, ErrorCode.HARDWARE_TYPE_UNAVAILABLE)
      level
    },
    "getKeyEntry" to { a -> locked { entry(a[0]).let { e -> KeyEntryResponse().also { it.metadata = e.metadata(); it.iSecurityLevel = if (e.key) level else null } } } },
    "updateSubcomponent" to { a -> locked { update(a[0] as KeyDescriptor, a[1] as ByteArray?, a[2] as ByteArray?) } },
    "listEntries" to { a -> locked { list(a[0]) } },
    "listEntriesBatched" to { a -> locked { list(a[0], a[2] as String?) } },
    "getNumberOfEntries" to { a -> locked { list(a[0]).size } },
    "deleteKey" to { a -> locked { entries.remove(entry(a[0]).alias); null } },
  )

  private val level by lazy {
    val answers = mapOf<String, Answer>(
      "generateKey" to { a -> store(a) { generate(it) } },
      "importKey" to { a -> store(a) { import(it, a[4] as ByteArray) } },
      "importWrappedKey" to { _ -> fail(ErrorCode.UNIMPLEMENTED) },
      "deleteKey" to { a -> locked { entries.remove(entry(a[0]).alias); null } },
      "createOperation" to { a -> operation(locked { entry(a[0]) }, asked(a[1])) },
    )
    Fake(answers).implement(IKeystoreSecurityLevel::class.java, answers) as IKeystoreSecurityLevel
  }

  private fun fresh(size: Int) = ByteArray(size).also { random.nextBytes(it) }

  private fun <T> locked(what: () -> T): T = synchronized(entries, what)

  @Suppress("UNCHECKED_CAST") private fun asked(p: Any?) = Parameters((p as Array<KeyParameter>).toList())

  /** Other names than the app's own are the system's, or another app's that was granted. */
  private fun entry(of: Any?): Entry {
    val d = of as KeyDescriptor
    val found = when (d.domain) {
      Domain.APP -> entries[d.alias ?: fail(ResponseCode.INVALID_ARGUMENT)]
      Domain.KEY_ID -> entries.values.find { it.id == d.nspace }
      Domain.GRANT -> null
      else -> fail(ResponseCode.PERMISSION_DENIED)
    }
    return found ?: fail(ResponseCode.KEY_NOT_FOUND)
  }

  private fun list(domain: Any?, past: String? = null): Array<KeyDescriptor> {
    require(domain == Domain.APP, ResponseCode.PERMISSION_DENIED)
    return entries.keys.filter { past == null || it > past }.map { name -> KeyDescriptor().also { it.domain = Domain.APP; it.nspace = -1; it.alias = name } }.toTypedArray()
  }

  /** A key's certificates, or a certificate alone under a name nothing has. */
  private fun update(d: KeyDescriptor, certificate: ByteArray?, chain: ByteArray?) {
    if (d.domain == Domain.APP && d.alias != null && d.alias !in entries && certificate == null && chain != null) {
      entries[d.alias] = Entry(++last, d.alias, Parameters(emptyList()), null, null, null, chain)
      return
    }
    entry(d).let { it.certificate = certificate; it.chain = chain }
  }

  /** What was made or imported: a secret's bytes or a private key, and what is known of it beyond what was asked. */
  private class Made(val origin: Int, val secret: ByteArray?, val private: PrivateKey?, val certificate: ByteArray? = null, val more: List<KeyParameter> = emptyList())

  private fun store(a: Array<out Any?>, make: (Parameters) -> Made): KeyMetadata {
    val d = a[0] as KeyDescriptor
    require(d.domain == Domain.APP, ResponseCode.PERMISSION_DENIED)
    val name = d.alias ?: fail(ResponseCode.INVALID_ARGUMENT)
    val asked = asked(a[2])
    refuse(asked, a[1] != null)
    val made = try { make(asked) } catch (e: GeneralSecurityException) { throw ServiceSpecificException(ErrorCode.INVALID_ARGUMENT, e.toString()) }
    val now = System.currentTimeMillis()
    val kept = asked.all.filter { it.tag !in FOR_THE_CERTIFICATE } + made.more +
      parameter(Tag.ORIGIN, KeyParameterValue.origin(made.origin)) + parameter(Tag.CREATION_DATETIME, KeyParameterValue.dateTime(now))
    return locked { Entry(++last, name, Parameters(kept), made.secret, made.private, made.certificate, null).also { entries[name] = it }.metadata() }
  }

  /** What a phone without secure hardware refuses: to vouch for a key, or for itself. */
  private fun refuse(asked: Parameters, attestKey: Boolean) {
    require(Tag.ROLLBACK_RESISTANCE !in asked, ErrorCode.ROLLBACK_RESISTANCE_UNAVAILABLE)
    require(Tag.INCLUDE_UNIQUE_ID !in asked && Tag.DEVICE_UNIQUE_ATTESTATION !in asked, ResponseCode.PERMISSION_DENIED)
    require(ATTESTED_IDS.none { it in asked }, ErrorCode.CANNOT_ATTEST_IDS)
    require(Tag.ATTESTATION_CHALLENGE !in asked, ErrorCode.ATTESTATION_KEYS_NOT_PROVISIONED)
    require(!attestKey, ErrorCode.ATTESTATION_CHALLENGE_MISSING)
  }

  private fun generate(p: Parameters): Made {
    val size = p.number(Tag.KEY_SIZE)
    return when (p.number(Tag.ALGORITHM)) {
      Algorithm.AES, Algorithm.HMAC -> {
        checkSecret(p, size ?: fail(ErrorCode.UNSUPPORTED_KEY_SIZE))
        Made(KeyOrigin.GENERATED, fresh(size / 8), null)
      }
      Algorithm.RSA -> {
        require(size != null && size in 512..4096 && size % 8 == 0, ErrorCode.UNSUPPORTED_KEY_SIZE)
        val exponent = p.long(Tag.RSA_PUBLIC_EXPONENT) ?: fail(ErrorCode.INVALID_ARGUMENT)
        val pair = KeyPairGenerator.getInstance("RSA", crypto).run { initialize(RSAKeyGenParameterSpec(size!!, BigInteger.valueOf(exponent))); generateKeyPair() }
        Made(KeyOrigin.GENERATED, null, pair.private, certificate(pair, p))
      }
      Algorithm.EC -> {
        val curve = p.number(Tag.EC_CURVE) ?: CURVES.entries.find { it.value.second == size }?.key ?: fail(ErrorCode.UNSUPPORTED_KEY_SIZE)
        val pair = if (curve == EcCurve.CURVE_25519) {
          KeyPairGenerator.getInstance(over25519(p), crypto).generateKeyPair()
        } else {
          val (name, bits) = CURVES[curve] ?: fail(ErrorCode.UNSUPPORTED_EC_CURVE)
          require(size == null || size == bits, ErrorCode.INVALID_ARGUMENT)
          KeyPairGenerator.getInstance("EC", crypto).run { initialize(ECGenParameterSpec(name)); generateKeyPair() }
        }
        Made(KeyOrigin.GENERATED, null, pair.private, certificate(pair, p))
      }
      else -> fail(ErrorCode.UNSUPPORTED_ALGORITHM)
    }
  }

  /** The one curve is two algorithms, and a key is for one of them. */
  private fun over25519(p: Parameters): String {
    val purposes = p.numbers(Tag.PURPOSE)
    require(KeyPurpose.SIGN !in purposes || KeyPurpose.AGREE_KEY !in purposes, ErrorCode.INCOMPATIBLE_PURPOSE)
    val name = if (KeyPurpose.AGREE_KEY in purposes) "XDH" else "Ed25519"
    require(crypto.getService("KeyPairGenerator", name) != null, ErrorCode.UNSUPPORTED_EC_CURVE)
    return name
  }

  private fun checkSecret(p: Parameters, bits: Int) {
    if (p.number(Tag.ALGORITHM) == Algorithm.AES) {
      require(bits == 128 || bits == 192 || bits == 256, ErrorCode.UNSUPPORTED_KEY_SIZE)
      require(BlockMode.GCM !in p.numbers(Tag.BLOCK_MODE) || Tag.MIN_MAC_LENGTH in p, ErrorCode.MISSING_MIN_MAC_LENGTH)
      return
    }
    require(bits in 64..512 && bits % 8 == 0, ErrorCode.UNSUPPORTED_KEY_SIZE)
    require(p.numbers(Tag.DIGEST).size == 1 && p.number(Tag.DIGEST) != Digest.NONE, ErrorCode.UNSUPPORTED_DIGEST)
    require(Tag.MIN_MAC_LENGTH in p, ErrorCode.MISSING_MIN_MAC_LENGTH)
  }

  /** An imported key pair has no certificate until the provider gives it the app's, which it does at once. */
  private fun import(p: Parameters, data: ByteArray): Made {
    fun more(size: Int, vararg others: KeyParameter): List<KeyParameter> {
      require((p.number(Tag.KEY_SIZE) ?: size) == size, ErrorCode.IMPORT_PARAMETER_MISMATCH)
      return (listOf(parameter(Tag.KEY_SIZE, KeyParameterValue.integer(size))) + others).filter { it.tag !in p }
    }
    return when (p.number(Tag.ALGORITHM)) {
      Algorithm.AES, Algorithm.HMAC -> {
        checkSecret(p, data.size * 8)
        Made(KeyOrigin.IMPORTED, data.clone(), null, more = more(data.size * 8))
      }
      Algorithm.RSA -> {
        val key = KeyFactory.getInstance("RSA", crypto).generatePrivate(PKCS8EncodedKeySpec(data)) as? RSAPrivateCrtKey ?: fail(ErrorCode.INVALID_ARGUMENT)
        Made(KeyOrigin.IMPORTED, null, key, more = more(key.modulus.bitLength(), parameter(Tag.RSA_PUBLIC_EXPONENT, KeyParameterValue.longInteger(key.publicExponent.toLong()))))
      }
      Algorithm.EC -> {
        val data = PKCS8EncodedKeySpec(data)
        if (p.number(Tag.EC_CURVE) == EcCurve.CURVE_25519) return Made(KeyOrigin.IMPORTED, null, KeyFactory.getInstance(over25519(p), crypto).generatePrivate(data), more = more(256))
        val key = KeyFactory.getInstance("EC", crypto).generatePrivate(data) as ECPrivateKey
        val bits = key.params.curve.field.fieldSize
        val curve = CURVES.entries.find { it.value.second == bits }?.key ?: fail(ErrorCode.UNSUPPORTED_EC_CURVE)
        require((p.number(Tag.EC_CURVE) ?: curve) == curve, ErrorCode.IMPORT_PARAMETER_MISMATCH)
        Made(KeyOrigin.IMPORTED, null, key, more = more(bits, parameter(Tag.EC_CURVE, KeyParameterValue.ecCurve(curve))))
      }
      else -> fail(ErrorCode.UNSUPPORTED_ALGORITHM)
    }
  }

  private fun operation(e: Entry, asked: Parameters): CreateOperationResponse {
    require(e.key, ResponseCode.KEY_NOT_FOUND)
    val may = e.allowed
    val purpose = asked.number(Tag.PURPOSE) ?: fail(ResponseCode.INVALID_ARGUMENT)
    // A public key needs no storage: Android's own provider uses it outside.
    require(e.private == null || purpose != KeyPurpose.ENCRYPT && purpose != KeyPurpose.VERIFY, ErrorCode.UNSUPPORTED_PURPOSE)
    require(purpose in may.numbers(Tag.PURPOSE), ErrorCode.INCOMPATIBLE_PURPOSE)
    val now = System.currentTimeMillis()
    require(now >= (may.date(Tag.ACTIVE_DATETIME) ?: now), ErrorCode.KEY_NOT_YET_VALID)
    val end = if (purpose == KeyPurpose.ENCRYPT || purpose == KeyPurpose.SIGN) Tag.ORIGINATION_EXPIRE_DATETIME else Tag.USAGE_EXPIRE_DATETIME
    require(now <= (may.date(end) ?: now), ErrorCode.KEY_EXPIRED)
    // Nobody is there to touch a button or to confirm.
    require(Tag.TRUSTED_USER_PRESENCE_REQUIRED !in may, ErrorCode.PROOF_OF_PRESENCE_REQUIRED)
    require(Tag.TRUSTED_CONFIRMATION_REQUIRED !in may, ErrorCode.NO_USER_CONFIRMATION)
    var nonce: ByteArray? = null
    val work = try {
      when (may.number(Tag.ALGORITHM)) {
        Algorithm.AES -> aes(e.secret!!, may, asked, purpose == KeyPurpose.ENCRYPT) { nonce = it }
        Algorithm.HMAC -> hmac(e.secret!!, may, asked, purpose)
        Algorithm.RSA -> rsa(e.private!!, may, asked, purpose)
        else -> ec(e.private!!, may, asked, purpose)
      }
    } catch (x: GeneralSecurityException) { throw ServiceSpecificException(ErrorCode.UNKNOWN_ERROR, x.toString()) }
    return CreateOperationResponse().also { r ->
      r.iOperation = running(e, work)
      nonce?.let { iv -> r.parameters = KeyParameters().also { it.keyParameter = arrayOf(parameter(Tag.NONCE, KeyParameterValue.blob(iv))) } }
    }
  }

  /** `IKeystoreOperation` over [work], which is over once it is finished, given up or failed. */
  private fun running(e: Entry, work: Work): IKeystoreOperation {
    val lock = Any()
    var over = false
    var begun = false
    fun <T> step(ends: Boolean, what: () -> T): T = synchronized(lock) {
      require(!over, ErrorCode.INVALID_OPERATION_HANDLE)
      over = true
      val done = try { what() } catch (x: GeneralSecurityException) {
        throw ServiceSpecificException(
          when (x) {
            is AEADBadTagException -> ErrorCode.VERIFICATION_FAILED
            is BadPaddingException -> work.spoiled
            is IllegalBlockSizeException -> ErrorCode.INVALID_INPUT_LENGTH
            else -> ErrorCode.UNKNOWN_ERROR
          }, x.toString())
      }
      over = ends
      done
    }
    val answers = mapOf<String, Answer>(
      "updateAad" to { a -> step(false) { require(work.aad != null && !begun, ErrorCode.INVALID_TAG); work.aad!!(a[0] as ByteArray) }; null },
      "update" to { a -> step(false) { begun = true; work.update(a[0] as ByteArray)?.ifEmpty { null } } },
      "finish" to { a -> step(true) { work.finish(a[0] as ByteArray? ?: ByteArray(0)).also { used(e) } } },
      "abort" to { _ -> step(true) { null } },
    )
    return Fake(answers).implement(IKeystoreOperation::class.java, answers) as IKeystoreOperation
  }

  private fun ByteArray.ifEmpty(other: () -> ByteArray?) = if (isEmpty()) other() else this

  /** A key made for so many uses is gone after the last. */
  private fun used(e: Entry) = locked {
    val left = e.allowed.number(Tag.USAGE_COUNT_LIMIT) ?: return@locked
    if (left <= 1 && entries[e.alias] === e) entries.remove(e.alias)
    e.allowed = Parameters(e.allowed.all.map { if (it.tag == Tag.USAGE_COUNT_LIMIT) parameter(it.tag, KeyParameterValue.integer(left - 1)) else it })
  }

  private fun aes(key: ByteArray, may: Parameters, asked: Parameters, encrypt: Boolean, made: (ByteArray) -> Unit): Work {
    val mode = may.allowed(asked, Tag.BLOCK_MODE, ErrorCode.UNSUPPORTED_BLOCK_MODE, ErrorCode.INCOMPATIBLE_BLOCK_MODE)
    val padding = may.allowed(asked, Tag.PADDING, ErrorCode.UNSUPPORTED_PADDING_MODE, ErrorCode.INCOMPATIBLE_PADDING_MODE)
    val whole = mode == BlockMode.ECB || mode == BlockMode.CBC
    require(padding == PaddingMode.NONE || whole && padding == PaddingMode.PKCS7, ErrorCode.INCOMPATIBLE_PADDING_MODE)
    val way = if (encrypt) Cipher.ENCRYPT_MODE else Cipher.DECRYPT_MODE
    val secret = SecretKeySpec(key, "AES")
    val pad = if (padding == PaddingMode.PKCS7) "PKCS5Padding" else "NoPadding"
    fun cipher(name: String) = Cipher.getInstance("AES/$name/$pad", crypto)
    if (mode == BlockMode.ECB) return work(cipher("ECB").apply { init(way, secret) }, ErrorCode.INVALID_ARGUMENT)
    val length = if (mode == BlockMode.GCM) 12 else 16
    val given = asked.bytes(Tag.NONCE)
    require(given != null || encrypt, ErrorCode.MISSING_NONCE)
    require(given == null || !encrypt || Tag.CALLER_NONCE in may, ErrorCode.CALLER_NONCE_PROHIBITED)
    require(given == null || given.size == length, ErrorCode.INVALID_NONCE)
    val nonce = given ?: fresh(length)
    if (encrypt) made(nonce)
    if (mode != BlockMode.GCM) return work(cipher(if (mode == BlockMode.CBC) "CBC" else "CTR").apply { init(way, secret, IvParameterSpec(nonce)) }, ErrorCode.INVALID_ARGUMENT)
    val tag = asked.number(Tag.MAC_LENGTH) ?: fail(ErrorCode.MISSING_MAC_LENGTH)
    require(tag in 96..128 && tag % 8 == 0, ErrorCode.UNSUPPORTED_MAC_LENGTH)
    require(tag >= may.number(Tag.MIN_MAC_LENGTH)!!, ErrorCode.INVALID_MAC_LENGTH)
    val c = cipher("GCM").apply { init(way, secret, GCMParameterSpec(tag, nonce)) }
    var size = 0L
    return Work({ size += it.size; c.update(it) }, {
      require(encrypt || size + it.size >= tag / 8, ErrorCode.INVALID_INPUT_LENGTH)
      c.doFinal(it)
    }, ErrorCode.VERIFICATION_FAILED) { c.updateAAD(it) }
  }

  private fun hmac(key: ByteArray, may: Parameters, asked: Parameters, purpose: Int): Work {
    // Android's provider makes the code again to check one, and never asks for this.
    require(purpose == KeyPurpose.SIGN, ErrorCode.UNSUPPORTED_PURPOSE)
    val digest = may.allowed(asked, Tag.DIGEST, ErrorCode.UNSUPPORTED_DIGEST, ErrorCode.INCOMPATIBLE_DIGEST)
    val m = Mac.getInstance("Hmac${digest(digest)}", crypto).apply { init(SecretKeySpec(key, "Hmac")) }
    val bits = asked.number(Tag.MAC_LENGTH) ?: fail(ErrorCode.MISSING_MAC_LENGTH)
    require(bits % 8 == 0 && bits <= m.macLength * 8, ErrorCode.UNSUPPORTED_MAC_LENGTH)
    require(bits >= may.number(Tag.MIN_MAC_LENGTH)!!, ErrorCode.INVALID_MAC_LENGTH)
    return Work({ m.update(it); null }, { m.doFinal(it).copyOf(bits / 8) })
  }

  private fun signing(name: String, key: PrivateKey): Work {
    val s = Signature.getInstance(name, crypto).apply { initSign(key) }
    return Work({ s.update(it); null }, { s.update(it); s.sign() })
  }

  /** Everything at once, for what has no use for a part. */
  private fun whole(what: (ByteArray) -> ByteArray): Work {
    val all = ByteArrayOutputStream()
    return Work({ all.write(it); null }, { all.write(it); what(all.toByteArray()) })
  }

  private fun rsa(key: PrivateKey, may: Parameters, asked: Parameters, purpose: Int): Work {
    val padding = may.allowed(asked, Tag.PADDING, ErrorCode.UNSUPPORTED_PADDING_MODE, ErrorCode.INCOMPATIBLE_PADDING_MODE)
    fun cipher(name: String) = Cipher.getInstance("RSA/ECB/$name", crypto)
    val signs = purpose == KeyPurpose.SIGN
    val takes = if (signs) SIGNS else DECRYPTS
    require(padding in takes, ErrorCode.UNSUPPORTED_PADDING_MODE)
    val digest = if (signs || padding == PaddingMode.RSA_OAEP) may.allowed(asked, Tag.DIGEST, ErrorCode.UNSUPPORTED_DIGEST, ErrorCode.INCOMPATIBLE_DIGEST) else Digest.NONE
    return when (padding) {
      PaddingMode.NONE -> {
        require(digest == Digest.NONE, ErrorCode.INCOMPATIBLE_DIGEST)
        work(cipher("NoPadding").apply { init(Cipher.DECRYPT_MODE, key) }, ErrorCode.INVALID_ARGUMENT)
      }
      PaddingMode.RSA_PKCS1_1_5_SIGN -> signing(if (digest == Digest.NONE) "NONEwithRSA" else "${digest(digest)}withRSA", key)
      PaddingMode.RSA_PSS -> {
        require(digest != Digest.NONE, ErrorCode.INCOMPATIBLE_DIGEST)
        signing("${digest(digest)}withRSA/PSS", key)
      }
      PaddingMode.RSA_PKCS1_1_5_ENCRYPT -> work(cipher("PKCS1Padding").apply { init(Cipher.DECRYPT_MODE, key) }, ErrorCode.UNKNOWN_ERROR)
      else -> {
        require(digest != Digest.NONE, ErrorCode.INCOMPATIBLE_DIGEST)
        val mgf = asked.number(Tag.RSA_OAEP_MGF_DIGEST) ?: Digest.SHA1
        require(mgf in may.numbers(Tag.RSA_OAEP_MGF_DIGEST) || mgf == Digest.SHA1 && Tag.RSA_OAEP_MGF_DIGEST !in may, ErrorCode.INCOMPATIBLE_MGF_DIGEST)
        fun named(d: Int) = digest(d).replace("SHA", "SHA-")
        val how = OAEPParameterSpec(named(digest), "MGF1", MGF1ParameterSpec(named(mgf)), PSource.PSpecified.DEFAULT)
        work(cipher("OAEPPadding").apply { init(Cipher.DECRYPT_MODE, key, how) }, ErrorCode.UNKNOWN_ERROR)
      }
    }
  }

  private fun ec(key: PrivateKey, may: Parameters, asked: Parameters, purpose: Int): Work {
    val curve25519 = may.number(Tag.EC_CURVE) == EcCurve.CURVE_25519
    if (purpose == KeyPurpose.AGREE_KEY) {
      val name = if (curve25519) "XDH" else "EC"
      return whole { other ->
        val theirs = try { KeyFactory.getInstance(name, crypto).generatePublic(X509EncodedKeySpec(other)) } catch (e: GeneralSecurityException) { fail(ErrorCode.INVALID_ARGUMENT) }
        KeyAgreement.getInstance(if (curve25519) "XDH" else "ECDH", crypto).run { init(key); doPhase(theirs, true); generateSecret() }
      }
    }
    require(purpose == KeyPurpose.SIGN, ErrorCode.UNSUPPORTED_PURPOSE)
    val digest = may.allowed(asked, Tag.DIGEST, ErrorCode.UNSUPPORTED_DIGEST, ErrorCode.INCOMPATIBLE_DIGEST)
    if (curve25519) return signing("Ed25519", key)
    return signing(if (digest == Digest.NONE) "NONEwithECDSA" else "${digest(digest)}withECDSA", key)
  }

  /**
   * The certificate a new key pair comes with: signed by the key itself, with an empty signature when it may not
   * sign, and vouching for nothing.
   */
  private fun certificate(pair: KeyPair, p: Parameters): ByteArray {
    val purposes = p.numbers(Tag.PURPOSE)
    val signs = KeyPurpose.SIGN in purposes
    val (name, algorithm) = when {
      p.number(Tag.ALGORITHM) == Algorithm.RSA -> "SHA256withRSA" to Der.sequence(Der.id("1.2.840.113549.1.1.11"), Der.of(5))
      p.number(Tag.EC_CURVE) == EcCurve.CURVE_25519 && signs -> "Ed25519" to Der.sequence(Der.id("1.3.101.112"))
      else -> "SHA256withECDSA" to Der.sequence(Der.id("1.2.840.10045.4.3.2"))
    }
    val subject = p.bytes(Tag.CERTIFICATE_SUBJECT) ?: Der.name("Android Keystore Key")
    val serial = p.bytes(Tag.CERTIFICATE_SERIAL) ?: byteArrayOf(1)
    val validity = Der.sequence(Der.time(p.date(Tag.CERTIFICATE_NOT_BEFORE) ?: 0), Der.time(p.date(Tag.CERTIFICATE_NOT_AFTER) ?: 253_402_300_799_000))
    var usage = 0
    if (signs) usage = usage or 0x80
    if (KeyPurpose.DECRYPT in purposes) usage = usage or 0x30
    if (KeyPurpose.AGREE_KEY in purposes) usage = usage or 0x08
    if (KeyPurpose.ATTEST_KEY in purposes) usage = usage or 0x04
    val bits = Der.of(3, byteArrayOf(Integer.numberOfTrailingZeros(usage or 0x100).coerceAtMost(7).toByte(), usage.toByte()))
    val extensions = if (usage == 0) ByteArray(0) else Der.of(0xa3, Der.sequence(Der.sequence(Der.id("2.5.29.15"), Der.of(1, byteArrayOf(-1)), Der.of(4, bits))))
    val body = Der.sequence(Der.of(0xa0, Der.of(2, byteArrayOf(2))), Der.of(2, serial), algorithm, subject, validity, subject, pair.public.encoded, extensions)
    val signature = if (signs) Signature.getInstance(name, crypto).run { initSign(pair.private); update(body); sign() } else ByteArray(0)
    return Der.sequence(body, algorithm, Der.of(3, byteArrayOf(0) + signature))
  }

  private companion object {
    val SIGNS = setOf(PaddingMode.NONE, PaddingMode.RSA_PKCS1_1_5_SIGN, PaddingMode.RSA_PSS)
    val DECRYPTS = setOf(PaddingMode.NONE, PaddingMode.RSA_PKCS1_1_5_ENCRYPT, PaddingMode.RSA_OAEP)
    val FOR_THE_CERTIFICATE = setOf(Tag.CERTIFICATE_SERIAL, Tag.CERTIFICATE_SUBJECT, Tag.CERTIFICATE_NOT_BEFORE, Tag.CERTIFICATE_NOT_AFTER)
    val ATTESTED_IDS = setOf(
      Tag.ATTESTATION_ID_BRAND, Tag.ATTESTATION_ID_DEVICE, Tag.ATTESTATION_ID_PRODUCT, Tag.ATTESTATION_ID_SERIAL, Tag.ATTESTATION_ID_IMEI,
      Tag.ATTESTATION_ID_SECOND_IMEI, Tag.ATTESTATION_ID_MEID, Tag.ATTESTATION_ID_MANUFACTURER, Tag.ATTESTATION_ID_MODEL,
    )
  }
}

/** The little of DER a certificate is written in. */
private object Der {
  fun of(tag: Int, vararg parts: ByteArray): ByteArray {
    val body = parts.fold(ByteArray(0)) { all, it -> all + it }
    val length = if (body.size < 128) byteArrayOf(body.size.toByte())
      else BigInteger.valueOf(body.size.toLong()).toByteArray().dropWhile { it == 0.toByte() }.toByteArray().let { byteArrayOf((0x80 or it.size).toByte()) + it }
    return byteArrayOf(tag.toByte()) + length + body
  }

  fun sequence(vararg parts: ByteArray) = of(0x30, *parts)

  fun id(dotted: String): ByteArray {
    val n = dotted.split('.').map(String::toInt)
    val bytes = (listOf(n[0] * 40 + n[1]) + n.drop(2)).flatMap { v ->
      generateSequence(v) { (it ushr 7).takeIf { rest -> rest > 0 } }.mapIndexed { i, part -> (part and 0x7f or if (i > 0) 0x80 else 0).toByte() }.toList().reversed()
    }
    return of(6, bytes.toByteArray())
  }

  fun name(common: String) = sequence(of(0x31, sequence(id("2.5.4.3"), of(12, common.toByteArray()))))

  /** Two digits for the year up to 2049, as certificates have it. */
  fun time(at: Long): ByteArray {
    val short = at < 2_524_608_000_000
    val format = SimpleDateFormat(if (short) "yyMMddHHmmss'Z'" else "yyyyMMddHHmmss'Z'", Locale.ROOT).apply { timeZone = TimeZone.getTimeZone("UTC") }
    return of(if (short) 23 else 24, format.format(Date(at)).toByteArray())
  }
}
