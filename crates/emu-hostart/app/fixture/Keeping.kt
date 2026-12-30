// A screen that keeps keys in Android's key storage and uses each, a line for every answer: the same on a phone.
package simee.fixture.broadcasts

import android.app.Activity
import android.os.Bundle
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties as P
import android.security.keystore.KeyProtection
import android.widget.TextView
import java.security.Key
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.Signature
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.security.spec.MGF1ParameterSpec
import java.util.Date
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.KeyGenerator
import javax.crypto.Mac
import javax.crypto.SecretKey
import javax.crypto.SecretKeyFactory
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.OAEPParameterSpec
import javax.crypto.spec.PSource
import javax.crypto.spec.SecretKeySpec

private const val STORE = "AndroidKeyStore"
private const val BOTH = P.PURPOSE_ENCRYPT or P.PURPOSE_DECRYPT
private val WORDS = "what the app keeps".toByteArray()

class Keeping : Activity() {
  private val said = ArrayList<String>()
  private val store = KeyStore.getInstance(STORE).apply { load(null) }

  /** The answer, or the error and the first reason under it with the storage's own number. */
  private fun say(name: String, what: () -> Any?) {
    val answer = try { what() } catch (e: Throwable) {
      val from = generateSequence(e.cause) { it.cause }.filterIsInstance<android.security.KeyStoreException>().firstOrNull()
      e.javaClass.simpleName + (from?.let { " ${it.numericErrorCode}" } ?: "")
    }
    said += "$name: $answer"
  }

  private fun spec(name: String, purposes: Int, more: KeyGenParameterSpec.Builder.() -> Unit) = KeyGenParameterSpec.Builder(name, purposes).apply(more).build()

  private fun secret(name: String, algorithm: String, purposes: Int, more: KeyGenParameterSpec.Builder.() -> Unit): SecretKey =
    KeyGenerator.getInstance(algorithm, STORE).run { init(spec(name, purposes, more)); generateKey() }

  private fun pair(name: String, algorithm: String, purposes: Int, more: KeyGenParameterSpec.Builder.() -> Unit) =
    KeyPairGenerator.getInstance(algorithm, STORE).run { initialize(spec(name, purposes, more)); generateKeyPair() }

  private fun hex(b: ByteArray) = b.joinToString("") { "%02x".format(it) }

  /** There and back, the second time with the key as the storage gives it. */
  private fun round(name: String, cipher: String, key: Key, iv: (ByteArray) -> java.security.spec.AlgorithmParameterSpec?) = say(cipher) {
    val there = Cipher.getInstance(cipher).run { init(Cipher.ENCRYPT_MODE, key); (this.iv ?: ByteArray(0)) to doFinal(WORDS) }
    val back = Cipher.getInstance(cipher).run { init(Cipher.DECRYPT_MODE, store.getKey(name, null), iv(there.first)); doFinal(there.second) }
    "${there.first.size} ${there.second.size} ${back.contentEquals(WORDS)}"
  }

  private fun secrets() {
    val modes = arrayOf(P.BLOCK_MODE_GCM, P.BLOCK_MODE_CBC, P.BLOCK_MODE_CTR)
    val aes = secret("aes", "AES", BOTH) { setBlockModes(*modes); setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE, P.ENCRYPTION_PADDING_PKCS7); setKeySize(256) }
    round("aes", "AES/GCM/NoPadding", aes) { GCMParameterSpec(128, it) }
    round("aes", "AES/CBC/PKCS7Padding", aes, ::IvParameterSpec)
    round("aes", "AES/CTR/NoPadding", aes, ::IvParameterSpec)
    fun gcm(way: Int, key: Key = aes, iv: ByteArray? = null) = Cipher.getInstance("AES/GCM/NoPadding").apply { if (iv == null) init(way, key) else init(way, key, GCMParameterSpec(128, iv)) }
    say("signed beside") {
      val c = gcm(Cipher.ENCRYPT_MODE).apply { updateAAD(WORDS) }
      val all = c.update(ByteArray(100_000)).orEmpty() + c.doFinal()
      gcm(Cipher.DECRYPT_MODE, iv = c.iv).run { updateAAD(WORDS); doFinal(all) }.size
    }
    say("changed") { gcm(Cipher.DECRYPT_MODE, iv = ByteArray(12)).doFinal(ByteArray(40)) }
    say("too short") { gcm(Cipher.DECRYPT_MODE, iv = ByteArray(12)).doFinal(ByteArray(4)) }
    say("own IV") { gcm(Cipher.ENCRYPT_MODE, iv = ByteArray(12)) }
    say("no whole block") { Cipher.getInstance("AES/CBC/NoPadding").run { init(Cipher.ENCRYPT_MODE, aes); doFinal(WORDS) } }
    say("bad padding") { Cipher.getInstance("AES/CBC/PKCS7Padding").run { init(Cipher.DECRYPT_MODE, aes, IvParameterSpec(ByteArray(16))); doFinal(ByteArray(32)) } }
    say("another mode") { Cipher.getInstance("AES/ECB/PKCS7Padding").init(Cipher.ENCRYPT_MODE, aes) }
    say("shown") { aes.encoded }
    say("told") { info(SecretKeyFactory.getInstance("AES", STORE).getKeySpec(aes, KeyInfo::class.java) as KeyInfo) }
    say("kept by") { (SecretKeyFactory.getInstance("AES", STORE).getKeySpec(aes, KeyInfo::class.java) as KeyInfo).run { "$securityLevel $isInsideSecureHardware" } }
    say("only reads") { gcm(Cipher.ENCRYPT_MODE, secret("reads", "AES", P.PURPOSE_DECRYPT) { setBlockModes(P.BLOCK_MODE_GCM); setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE) }) }

    // Known answers: a key given to the storage works as the one outside.
    val known = ByteArray(32) { it.toByte() }
    say("HMAC") {
      store.setEntry("mac", KeyStore.SecretKeyEntry(SecretKeySpec(known, "HmacSHA256")), KeyProtection.Builder(P.PURPOSE_SIGN).build())
      val outside = Mac.getInstance("HmacSHA256").run { init(SecretKeySpec(known, "HmacSHA256")); doFinal(WORDS) }
      val inside = Mac.getInstance("HmacSHA256").run { init(store.getKey("mac", null)); doFinal(WORDS) }
      "${inside.contentEquals(outside)} ${hex(inside).take(16)}"
    }
    say("given") {
      val how = KeyProtection.Builder(BOTH).setBlockModes(P.BLOCK_MODE_ECB).setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE).setRandomizedEncryptionRequired(false).build()
      store.setEntry("ecb", KeyStore.SecretKeyEntry(SecretKeySpec(known, "AES")), how)
      hex(Cipher.getInstance("AES/ECB/NoPadding").run { init(Cipher.ENCRYPT_MODE, store.getKey("ecb", null)); doFinal(ByteArray(16)) })
    }
    say("later") { gcm(Cipher.ENCRYPT_MODE, secret("later", "AES", BOTH) { setBlockModes(P.BLOCK_MODE_GCM); setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE); setKeyValidityStart(Date(System.currentTimeMillis() + 86_400_000)) }) }
    say("over") { gcm(Cipher.ENCRYPT_MODE, secret("over", "AES", BOTH) { setBlockModes(P.BLOCK_MODE_GCM); setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE); setKeyValidityEnd(Date(1000)) }) }
    say("once") {
      val once = secret("once", "AES", BOTH) { setBlockModes(P.BLOCK_MODE_GCM); setEncryptionPaddings(P.ENCRYPTION_PADDING_NONE); setMaxUsageCount(1) }
      gcm(Cipher.ENCRYPT_MODE, once).doFinal(WORDS)
      "${store.containsAlias("once")} " + try { gcm(Cipher.ENCRYPT_MODE, once) } catch (e: Exception) { e.javaClass.simpleName }
    }
    say("StrongBox") { secret("strong", "AES", BOTH) { setIsStrongBoxBacked(true) } }
    say("asks its owner") { secret("asks", "AES", BOTH) { setUserAuthenticationRequired(true) } }
  }

  private fun info(i: KeyInfo) =
    "${i.keySize} ${i.origin} ${i.purposes} ${i.blockModes.sorted()} ${i.encryptionPaddings.sorted()} ${i.signaturePaddings.sorted()} ${i.digests.sorted()} ${i.isUserAuthenticationRequired} ${i.remainingUsageCount}"

  private fun signs(name: String, how: String, key: PrivateKey, more: Signature.() -> Unit = {}) = say(how) {
    val made = Signature.getInstance(how).run { initSign(key); more(); update(WORDS); sign() }
    val holds = Signature.getInstance(how).run { initVerify(store.getCertificate(name).publicKey); more(); update(WORDS); verify(made) }
    "$holds ${Signature.getInstance(how).run { initVerify(store.getCertificate(name)); more(); update(WORDS + 1); verify(made) }}"
  }

  private fun pairs() {
    val digests = arrayOf(P.DIGEST_SHA256, P.DIGEST_SHA512, P.DIGEST_NONE)
    val ec = pair("ec", "EC", P.PURPOSE_SIGN or P.PURPOSE_VERIFY) { setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1")); setDigests(*digests) }
    signs("ec", "SHA256withECDSA", ec.private)
    signs("ec", "SHA512withECDSA", store.getKey("ec", null) as PrivateKey)
    say("another digest") { Signature.getInstance("SHA384withECDSA").initSign(ec.private) }
    say("EC told") { info(KeyFactory.getInstance("EC", STORE).getKeySpec(ec.private, KeyInfo::class.java)) }
    say("certificate") {
      val c = store.getCertificate("ec") as X509Certificate
      c.verify(c.publicKey)
      "${c.version} ${c.serialNumber} ${c.subjectX500Principal.name} ${c.issuerX500Principal.name} ${c.notBefore.time} ${c.notAfter.time} ${c.sigAlgName} ${c.keyUsage?.toList()?.indexOf(true)} ${c.publicKey == ec.public} ${store.getCertificateChain("ec").size}"
    }
    say("ECDH") {
      val mine = pair("agree", "EC", P.PURPOSE_AGREE_KEY) { setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1")) }
      val other = KeyPairGenerator.getInstance("EC").run { initialize(ECGenParameterSpec("secp256r1")); generateKeyPair() }
      val here = KeyAgreement.getInstance("ECDH", STORE).run { init(mine.private); doPhase(other.public, true); generateSecret() }
      val there = KeyAgreement.getInstance("ECDH").run { init(other.private); doPhase(mine.public, true); generateSecret() }
      "${here.size} ${here.contentEquals(there)}"
    }
    say("Ed25519") {
      val ed = pair("ed", "EC", P.PURPOSE_SIGN) { setAlgorithmParameterSpec(ECGenParameterSpec("ed25519")); setDigests(P.DIGEST_NONE) }
      val made = Signature.getInstance("Ed25519").run { initSign(ed.private); update(WORDS); sign() }
      "${ed.public.algorithm} ${made.size}"
    }
    say("XDH") { pair("x", "XDH", P.PURPOSE_AGREE_KEY) { setAlgorithmParameterSpec(ECGenParameterSpec("x25519")) }.public.algorithm }
    say("vouched for") { pair("vouched", "EC", P.PURPOSE_SIGN) { setDigests(P.DIGEST_SHA256); setAttestationChallenge(WORDS) }; store.getCertificateChain("vouched").size }
    val rsa = pair("rsa", "RSA", P.PURPOSE_SIGN or P.PURPOSE_VERIFY) { setKeySize(2048); setDigests(*digests); setSignaturePaddings(P.SIGNATURE_PADDING_RSA_PKCS1, P.SIGNATURE_PADDING_RSA_PSS) }
    signs("rsa", "SHA256withRSA", rsa.private)
    signs("rsa", "SHA256withRSA/PSS", rsa.private)
    signs("rsa", "SHA512withRSA/PSS", rsa.private)
    val opens = pair("opens", "RSA", BOTH) { setKeySize(2048); setDigests(P.DIGEST_SHA256, P.DIGEST_SHA1); setEncryptionPaddings(P.ENCRYPTION_PADDING_RSA_OAEP, P.ENCRYPTION_PADDING_RSA_PKCS1) }
    fun crossed(name: String, how: OAEPParameterSpec?) = say(name) {
      val there = Cipher.getInstance(name).run { init(Cipher.ENCRYPT_MODE, opens.public, how); doFinal(WORDS) }
      Cipher.getInstance(name).run { init(Cipher.DECRYPT_MODE, opens.private, how); doFinal(there) }.contentEquals(WORDS)
    }
    crossed("RSA/ECB/PKCS1Padding", null)
    crossed("RSA/ECB/OAEPWithSHA-256AndMGF1Padding", OAEPParameterSpec("SHA-256", "MGF1", MGF1ParameterSpec.SHA1, PSource.PSpecified.DEFAULT))
    say("not sealed") { Cipher.getInstance("RSA/ECB/OAEPWithSHA-256AndMGF1Padding").run { init(Cipher.DECRYPT_MODE, opens.private); doFinal(ByteArray(256) { 1 }) } }
    say("RSA told") { info(KeyFactory.getInstance("RSA", STORE).getKeySpec(opens.private, KeyInfo::class.java)) }
    say("a pair given") {
      val outside = KeyPairGenerator.getInstance("EC").run { initialize(ECGenParameterSpec("secp256r1")); generateKeyPair() }
      store.setEntry("given", KeyStore.PrivateKeyEntry(outside.private, arrayOf(store.getCertificate("ec"))), KeyProtection.Builder(P.PURPOSE_SIGN).setDigests(P.DIGEST_SHA256).build())
      val made = Signature.getInstance("SHA256withECDSA").run { initSign(store.getKey("given", null) as PrivateKey); update(WORDS); sign() }
      Signature.getInstance("SHA256withECDSA").run { initVerify(outside.public); update(WORDS); verify(made) }
    }
  }

  private fun names() {
    say("names") { store.aliases().toList() }
    say("kinds") { listOf(store.isKeyEntry("aes"), store.isCertificateEntry("aes"), store.isKeyEntry("ec"), store.isKeyEntry("nobody"), store.getKey("nobody", null)) }
    say("a certificate") { store.setCertificateEntry("friend", store.getCertificate("ec")); listOf(store.isCertificateEntry("friend"), store.isKeyEntry("friend"), store.getKey("friend", null), store.getCertificateAlias(store.getCertificate("rsa"))) }
    say("deleted") {
      val key = store.getKey("aes", null)
      store.deleteEntry("aes")
      store.deleteEntry("nobody")
      "${store.containsAlias("aes")} " + try { Cipher.getInstance("AES/GCM/NoPadding").init(Cipher.ENCRYPT_MODE, key) } catch (e: Exception) { e.javaClass.simpleName }
    }
    say("left") { store.aliases().toList().onEach(store::deleteEntry).size to store.size() }
  }

  private fun ByteArray?.orEmpty() = this ?: ByteArray(0)

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    store.aliases().toList().forEach(store::deleteEntry)
    say("providers") { java.security.Security.getProviders().map { it.name } }
    for (part in listOf(::secrets, ::pairs, ::names)) try { part() } catch (e: Throwable) { said += "STOPPED: ${e.stackTraceToString()}" }
    said += "digest ${hex(MessageDigest.getInstance("SHA-256").digest(WORDS)).take(8)}"
    android.util.Log.i("simee.fixture", said.joinToString("\n"))
    setContentView(TextView(this).apply { text = said.joinToString("\n"); textSize = 7f })
  }
}
