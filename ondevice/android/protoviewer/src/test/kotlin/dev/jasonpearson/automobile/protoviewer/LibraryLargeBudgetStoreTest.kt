package dev.jasonpearson.automobile.protoviewer

import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeLoadResult
import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeSaveRequest
import dev.jasonpearson.automobile.protocol.PrototypeBundleReadResult
import dev.jasonpearson.automobile.protocol.PrototypeBundleReader
import dev.jasonpearson.automobile.protocol.PrototypeContent
import dev.jasonpearson.automobile.protocol.PrototypeMediaAsset
import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** A large-budget import saves and reloads through the real directory store (#18804). */
class LibraryLargeBudgetStoreTest {
  @get:Rule val temp = TemporaryFolder()

  @Test
  fun largeBudgetSpecSavesAndReloadsThroughTheDirectoryStore() {
    val root = File(temp.root, "prototypes")
    val repository =
      DirectoryLibraryRepository(
        librarySavedStore(root),
        FakeLibraryFiles(),
        LibraryStorage(FakePrototypeStorage()),
        IdGenerator { FIRST },
        LibraryClock { 42L },
      )
    val request = SavedPrototypeSaveRequest("feed", "Feed", feedSpec(2001), emptyList())
    val added = repository.add(request, LibrarySource.file)
    assertTrue("$added", added is LibraryResult.Success)
    // A fresh store instance reloads (and revalidates) the saved spec with the same budget.
    assertTrue(librarySavedStore(root).load(FIRST) is SavedPrototypeLoadResult.Loaded)
  }

  @Test
  fun specOverTheBaseByteCapSavesAndReloads() {
    val root = File(temp.root, "prototypes")
    val repository =
      DirectoryLibraryRepository(
        librarySavedStore(root),
        FakeLibraryFiles(),
        LibraryStorage(FakePrototypeStorage()),
        IdGenerator { FIRST },
        LibraryClock { 42L },
      )
    // Over the base 1 MiB spec cap, within the large budget's 4 MiB.
    val spec = feedSpec(1, blob = "x".repeat(1024 * 1024 + 4096))
    val added =
      repository.add(SavedPrototypeSaveRequest("big", "Big", spec, emptyList()), LibrarySource.file)
    assertTrue("$added", added is LibraryResult.Success)
    assertTrue(librarySavedStore(root).load(FIRST) is SavedPrototypeLoadResult.Loaded)
  }

  /**
   * ProtoViewer has no media module, so its library refuses such a spec, but the store and share
   * keep its files.
   */
  @Test
  fun aPrototypeWithMediaIsStoredAndSharedButNotListed() {
    val store = librarySavedStore(File(temp.root, "prototypes"))
    val repository =
      DirectoryLibraryRepository(
        store,
        FakeLibraryFiles(),
        LibraryStorage(FakePrototypeStorage()),
        IdGenerator { FIRST },
        LibraryClock { 42L },
      )
    val clip = byteArrayOf(0, 0, 0, 0x18) + "ftypisom".toByteArray()
    val media = mapOf("clip" to PrototypeMediaAsset("video/mp4", PrototypeContent.of(clip)))
    val spec =
      """{"id":"reel","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},""" +
        """"root":{"type":"videoPlayer","id":"player","source":{"asset":"clip"}}}"""
    val request = SavedPrototypeSaveRequest(FIRST, "Reel", spec, emptyList(), media)
    assertEquals(
      LibraryResult.Failure(LibraryError.Invalid),
      repository.add(request, LibrarySource.file),
    )

    store.save(request)
    val saved = store.load(FIRST) as SavedPrototypeLoadResult.Loaded
    val entry = LibraryEntry(FIRST, "Reel", 0, 0, LibrarySource.file, "", emptyList(), false)
    val listed =
      object : LibraryRepository by repository {
        override fun get(libraryId: String) = LibraryResult.Success(LibraryPrototype(entry, saved))
      }
    val files = FakeExportFiles()
    val export = CanonicalLibrarySharer(listed, files, IdGenerator { SECOND }).prepare(FIRST)
    val name = (export as LibraryResult.Success).value.name
    val read = PrototypeBundleReader.read(files.files.getValue(name))
    val shared = (read as PrototypeBundleReadResult.Success).bundle
    assertArrayEquals(clip, shared.media.getValue("clip").content.bytes())
  }

  @Test
  fun overTheLargeBudgetIsStillRefused() {
    val repository =
      DirectoryLibraryRepository(
        librarySavedStore(File(temp.root, "prototypes")),
        FakeLibraryFiles(),
        LibraryStorage(FakePrototypeStorage()),
        IdGenerator { FIRST },
        LibraryClock { 42L },
      )
    val request = SavedPrototypeSaveRequest("feed", "Feed", feedSpec(10_001), emptyList())
    assertEquals(
      false,
      repository.add(request, LibrarySource.file) is LibraryResult.Success,
    )
  }

  private fun feedSpec(rows: Int, blob: String? = null): String {
    val items = (0 until rows).joinToString(",") { """{"id":$it}""" }
    val extra = blob?.let { ""","blob":"$it"""" }.orEmpty()
    return """{"id":"feed","window":{"placement":{"type":"fullscreen"}},""" +
      """"root":{"type":"list","repeat":{"items":{"path":"/feed/items"},"as":"post","key":"id"},""" +
      """"children":[{"type":"text","text":"{post.id}"}]},"data":{"feed":{"items":[$items]}$extra}}"""
  }
}
