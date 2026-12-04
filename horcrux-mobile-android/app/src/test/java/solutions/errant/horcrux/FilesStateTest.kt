package solutions.errant.horcrux

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FilesStateTest {
    private fun listing(req: Int, path: String, vararg e: String, root: String = "Home", error: String? = null): FilesEvent {
        val entries = e.joinToString(",") { "{\"name\":\"${it.trimEnd('/')}\",\"dir\":${it.endsWith("/")},\"size\":${it.length * 100},\"mtime\":1700000000}" }
        val err = if (error == null) "null" else "\"$error\""
        return FilesEvent.parse("{\"t\":\"listing\",\"req\":$req,\"path\":\"$path\",\"root\":\"$root\",\"entries\":[$entries],\"error\":$err}")!!
    }

    @Test
    fun parsesEveryEventShapeOfTheCore() {
        val l = listing(3, "docs", "a.txt", "sub/") as FilesEvent.Listing
        assertEquals(3, l.req); assertEquals("docs", l.path); assertEquals("Home", l.root)
        assertEquals(2, l.entries.size); assertTrue(l.entries[1].dir); assertEquals(500L, l.entries[0].size); assertNull(l.error)

        val p = FilesEvent.parse("""{"t":"progress","id":7,"up":true,"name":"x.bin","bytes":10,"size":40}""") as FilesEvent.Progress
        assertEquals(7, p.id); assertTrue(p.up); assertEquals(10L, p.bytes); assertEquals(40L, p.size)

        val d = FilesEvent.parse("""{"t":"done","id":7,"up":false,"name":"x.bin","size":40,"path":"/cache/x.bin"}""") as FilesEvent.Done
        assertFalse(d.up); assertEquals("/cache/x.bin", d.path)

        val f = FilesEvent.parse("""{"t":"failed","id":7,"name":"x.bin","error":"disk full"}""") as FilesEvent.Failed
        assertEquals("disk full", f.error)

        val pr = FilesEvent.parse("""{"t":"print","id":4000000001,"name":"job.pdf","size":900,"mime":"application/pdf","path":"/p/job.pdf"}""") as FilesEvent.Print
        assertEquals(4000000001L, pr.id); assertEquals("application/pdf", pr.mime)
    }

    @Test
    fun listingErrorAndUnknownOrBrokenJsonAreHandled() {
        val l = FilesEvent.parse("""{"t":"listing","req":1,"path":"","root":"","entries":[],"error":"no such folder"}""") as FilesEvent.Listing
        assertEquals("no such folder", l.error)
        assertNull(FilesEvent.parse("""{"t":"mystery"}"""))
        assertNull(FilesEvent.parse("not json"))
        assertNull(FilesEvent.parse(""))
        // a listing without entries, a print without mime
        val e = FilesEvent.parse("""{"t":"listing","req":2,"path":"a"}""") as FilesEvent.Listing
        assertTrue(e.entries.isEmpty())
        assertEquals("application/pdf", (FilesEvent.parse("""{"t":"print","id":1,"name":"a.pdf","size":1,"path":"/a"}""") as FilesEvent.Print).mime)
    }

    @Test
    fun foldersComeFirstThenFilesWithoutRegardToCase() {
        val s = FilesState()
        val req = s.beginList()
        assertEquals(FilesState.Change.LISTING, s.apply(listing(req, "", "b.txt", "Zeta/", "alpha/", "A.txt", "beta.txt")))
        assertEquals(listOf("alpha", "Zeta", "A.txt", "b.txt", "beta.txt"), s.entries.map { it.name })
    }

    @Test
    fun hiddenFilesCanBeFilteredAndShownAgain() {
        val s = FilesState(showHidden = false)
        s.apply(listing(s.beginList(), "", ".bashrc", "docs/", "a.txt"))
        assertEquals(listOf("docs", "a.txt"), s.entries.map { it.name })
        s.showHidden = true
        assertEquals(listOf("docs", ".bashrc", "a.txt"), s.entries.map { it.name })
    }

    @Test
    fun anAnswerToAnOlderRequestIsDropped() {
        val s = FilesState()
        val first = s.beginList()
        val second = s.beginList()
        assertEquals(FilesState.Change.NONE, s.apply(listing(first, "old", "stale.txt")))
        assertTrue(s.loading)
        assertEquals(FilesState.Change.LISTING, s.apply(listing(second, "new", "fresh.txt")))
        assertFalse(s.loading)
        assertEquals("new", s.path)
        assertEquals(listOf("fresh.txt"), s.entries.map { it.name })
    }

    @Test
    fun aFailedListingKeepsTheFolderAndShowsTheError() {
        val s = FilesState()
        s.apply(listing(s.beginList(), "docs", "a.txt"))
        s.apply(listing(s.beginList(), "gone", error = "not found"))
        assertEquals("not found", s.error)
        assertEquals("docs", s.path)
        assertEquals(1, s.entries.size)
        s.apply(listing(s.beginList(), "docs", "a.txt", "b.txt"))
        assertNull(s.error)
        assertEquals(2, s.entries.size)
    }

    @Test
    fun breadcrumbAndParent() {
        val s = FilesState()
        s.apply(listing(s.beginList(), "/a/b/c/", root = "Documents"))
        assertEquals(listOf(Crumb("Documents", ""), Crumb("a", "a"), Crumb("b", "a/b"), Crumb("c", "a/b/c")), s.breadcrumb())
        assertEquals("a/b", s.parentPath())
        assertEquals("a/b/c/f.txt", s.childPath("f.txt"))
        s.apply(listing(s.beginList(), "a"))
        assertEquals("", s.parentPath())
        s.apply(listing(s.beginList(), ""))
        assertNull(s.parentPath())
        assertEquals("f.txt", s.childPath("f.txt"))
        assertEquals("/", FilesState().breadcrumb()[0].label)
    }

    @Test
    fun aTransferRunsToTheEnd() {
        val s = FilesState()
        val id = s.newTransferId()
        s.startTransfer(id, true, "x.bin", 1000)
        assertEquals(FilesState.Change.TRANSFERS, s.apply(FilesEvent.Progress(id, true, "x.bin", 250, 1000)))
        assertEquals(0.25f, s.transfers[id]!!.fraction, 0.001f)
        s.apply(FilesEvent.Done(id, true, "x.bin", 1000, "docs/x.bin"))
        val t = s.transfers[id]!!
        assertEquals(XferState.DONE, t.state)
        assertEquals(1f, t.fraction, 0f)
        assertEquals("docs/x.bin", t.path)
        // events after the end change nothing
        assertEquals(FilesState.Change.NONE, s.apply(FilesEvent.Progress(id, true, "x.bin", 5, 1000)))
        assertEquals(1000L, t.bytes)
    }

    @Test
    fun aFailedTransferShowsItsErrorAndALateDoneDoesNotUndoIt() {
        val s = FilesState()
        val id = s.newTransferId()
        s.startTransfer(id, false, "r.txt", 10)
        s.apply(FilesEvent.Failed(id, "r.txt", "permission denied"))
        assertEquals(XferState.FAILED, s.transfers[id]!!.state)
        assertEquals("permission denied", s.transfers[id]!!.error)
        assertEquals(FilesState.Change.NONE, s.apply(FilesEvent.Done(id, false, "r.txt", 10, "/x")))
        assertEquals(XferState.FAILED, s.transfers[id]!!.state)
    }

    @Test
    fun cancelIsFinalAndFinishedTransfersCanBeCleared() {
        val s = FilesState()
        val a = s.newTransferId(); val b = s.newTransferId(); val c = s.newTransferId()
        assertEquals(1, a); assertEquals(2, b)
        s.startTransfer(a, true, "a", 10); s.startTransfer(b, false, "b", 10); s.startTransfer(c, true, "c", 10)
        assertTrue(s.cancel(a))
        assertFalse(s.cancel(a))
        assertEquals(FilesState.Change.NONE, s.apply(FilesEvent.Done(a, true, "a", 10, "a")))
        assertEquals(XferState.CANCELLED, s.transfers[a]!!.state)
        s.apply(FilesEvent.Done(b, false, "b", 10, "/b"))
        val gone = s.clearFinished()
        assertEquals(setOf(a, b), gone.map { it.id }.toSet())
        assertEquals(listOf(c), s.transfers.keys.toList())
        assertFalse(s.cancel(99))
    }

    @Test
    fun anEventForAnUnknownTransferStillShowsAndAnAppSideFailureIsKept() {
        val s = FilesState()
        s.apply(FilesEvent.Failed(42, "mystery.bin", "boom"))
        assertEquals("boom", s.transfers[42]!!.error)
        val t = s.failLocal(43, true, "big.iso", "Not enough free space")
        assertEquals(XferState.FAILED, t.state)
        assertTrue(t.finished)
        assertEquals("Not enough free space", s.transfers[43]!!.error)
    }

    @Test
    fun printJobsArriveAreReplacedByIdAndRemoved() {
        val s = FilesState()
        assertEquals(FilesState.Change.PRINT, s.apply(FilesEvent.Print(9, "a.pdf", 100, "application/pdf", "/p/a.pdf")))
        s.apply(FilesEvent.Print(10, "b.pdf", 200, "application/pdf", "/p/b.pdf"))
        s.apply(FilesEvent.Print(9, "a2.pdf", 150, "application/pdf", "/p/a2.pdf"))
        assertEquals(listOf(10L, 9L), s.prints.map { it.id })
        assertEquals("a2.pdf", s.prints.last().name)
        assertNotNull(s.removePrint(10))
        assertNull(s.removePrint(10))
        assertEquals(1, s.prints.size)
    }

    @Test
    fun sizesAndNamesFormatForPeople() {
        assertEquals("0 B", FilesState.formatSize(0))
        assertEquals("1023 B", FilesState.formatSize(1023))
        assertEquals("1.0 KB", FilesState.formatSize(1024))
        assertEquals("1.0 MB", FilesState.formatSize(1048576))
        assertEquals("1.50 GB", FilesState.formatSize(1610612736))
        assertEquals("report.pdf", FilesState.safeName("report.pdf"))
        assertEquals("passwd", FilesState.safeName("../../etc/passwd"))
        assertEquals("evil.txt", FilesState.safeName("C:\\x\\evil.txt"))
        assertEquals("file", FilesState.safeName("  "))
        assertEquals("hidden", FilesState.safeName(".hidden"))
        assertEquals(200, FilesState.safeName("a".repeat(500)).length)
    }
}
