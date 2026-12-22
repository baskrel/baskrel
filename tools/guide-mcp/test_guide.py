"""Exercise the actual stdio process with disposable documentation."""
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


def call(name, **arguments):
    return "tools/call", {"name": name, "arguments": arguments}


def search(query, **extra):
    return call("guide_search", query=query, **extra)


def read(page):
    return call("guide_read", id=page)


def data(response):
    return json.loads(response["result"]["content"][0]["text"])


class Guide(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.docs = root / "docs/guide"
        self.shop = root / "extra"
        server = root / "tools/guide-mcp/guide.py"
        server.parent.mkdir(parents=True)
        shutil.copyfile(Path(__file__).with_name("guide.py"), server)
        self.command = [sys.executable, "-I", "-B", str(server)]
        self.admin = ["--internal", "--guide", f"shop={self.shop}"]
        (self.docs / "public").mkdir(parents=True)
        (self.docs / "internal").mkdir()
        (self.shop / "internal").mkdir(parents=True)
        self.manifest = self.docs / "public-pages.txt"
        self.manifest.write_text("invoices\ncheckout\n")
        (self.docs / "public/invoices.md").write_text(
            "# Factures\n\n## Paiement\nÉchéance de paiement pendant le checkout.\n")
        (self.docs / "public/checkout.md").write_text("# Checkout\nReview your cart.\n")
        (self.docs / "public/draft.md").write_text("# Unreviewed\nsecret\n")
        (self.docs / "internal/checkout.md").write_text("# Staff\nsecret\n")
        (self.shop / "internal/checkout.md").write_text("# Cashier\nsecret\n")

    def messages(self, *requests, args=()):
        start = [("initialize", {"protocolVersion": "2025-06-18"}),
                 ("notifications/initialized", {})]
        frames = []
        for i, (method, params) in enumerate(start + list(requests)):
            frame = {"jsonrpc": "2.0", "method": method, "params": params}
            if i != 1:
                frame["id"] = i
            frames.append(json.dumps(frame))
        out = subprocess.run(self.command + list(args), input="\n".join(frames) + "\n",
                             text=True, capture_output=True, check=True, timeout=5)
        responses = list(map(json.loads, out.stdout.splitlines()))
        self.assertEqual([m["id"] for m in responses], [0, *range(2, len(frames))])
        return responses[1:]

    def test_search_returns_reusable_citations_for_the_same_document(self):
        tools, results, limited, empty = self.messages(
            ("tools/list", {}), search("ECHEANCE paiement"),
            search("checkout", limit=1), search("checkout missing"))
        self.assertEqual(len(tools["result"]["tools"]), 2)
        match, = data(results)["matches"]
        page = data(self.messages(read(match["id"]))[0])
        self.assertIn("Échéance", match["excerpt"])
        self.assertIn("Échéance", page["markdown"].splitlines()[match["line"] - 1])
        self.assertEqual(match["section"], "Paiement")
        self.assertEqual(data(limited)["total"], 2)
        best, = data(limited)["matches"]
        self.assertEqual(best["id"], "core/public/checkout")
        self.assertFalse(data(empty)["matches"])

    def test_callers_cannot_enlarge_the_view_or_read_from_the_filesystem(self):
        results = self.messages(search("secret"), read("core/internal/checkout"),
                                read("core/public/../internal/checkout"),
                                read("core/public/draft"), search("secret", internal=True),
                                search("", limit=2), search("cart", limit=True),
                                search("cart", limit=500), read("shop/internal/checkout"))
        self.assertFalse(data(results[0])["matches"])
        for rejected in results[1:]:
            self.assertTrue(rejected["result"]["isError"])
            self.assertNotIn("secret", str(rejected))

    def test_discover_pages_without_guessing_search_terms(self):
        listing = data(self.messages(read("index"))[0])
        self.assertEqual({item["id"] for item in listing["pages"]},
                         {"core/public/invoices", "core/public/checkout"})
        private = data(self.messages(read("index"), args=self.admin)[0])
        self.assertIn("shop/internal/checkout", {item["id"] for item in private["pages"]})

    def test_explicit_trusted_view_namespaces_store_and_core(self):
        matches, store = self.messages(search("secret"), read("shop/internal/checkout"),
                                       args=self.admin)
        self.assertEqual({m["id"] for m in data(matches)["matches"]},
                         {"shop/internal/checkout", "core/internal/checkout"})
        self.assertIn("Cashier", data(store)["markdown"])

    def test_public_export_includes_only_reviewed_pages(self):
        exported = subprocess.check_output(self.command + ["--export-public"], text=True)
        self.assertNotIn("secret", exported)
        self.assertEqual({p["id"] for p in json.loads(exported)["pages"]},
                         {"core/public/invoices", "core/public/checkout"})
        self.reject(self.admin + ["--export-public"])
        self.reject(self.admin[1:])

    def reject(self, args):
        run = subprocess.run(self.command + args, capture_output=True, input=b"")
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(run.stdout, b"")

    def test_public_export_fails_closed_on_aliases_and_unsafe_references(self):
        page = self.docs / "public/invoices.md"
        page.unlink()
        page.symlink_to("../internal/checkout.md")
        self.reject(["--export-public"])
        page.unlink()
        page.write_text("# Link\n[Private](../internal/checkout.md)")
        self.reject(["--export-public"])
        self.manifest.write_text("../internal/checkout\n")
        self.reject(["--export-public"])
        self.manifest.unlink()
        self.reject(["--export-public"])


if __name__ == "__main__":
    unittest.main()
