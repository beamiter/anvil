#!/usr/bin/env python3
"""Static distribution-profile boundary guards; no Cargo compilation."""
from pathlib import Path
import re, unittest
ROOT=Path(__file__).resolve().parents[1]
FEATURES="shared-terminal,eva-handoff-recovery"
class ReleaseProfile(unittest.TestCase):
 def test_manifest_default_enables_durable_profile(self):
  s=(ROOT/"Cargo.toml").read_text();self.assertRegex(s,r'default\s*=\s*\["shared-terminal",\s*"eva-handoff-recovery"\]')
 def test_ordinary_release_paths_keep_manifest_defaults(self):
  for rel in ("scripts/dev.sh","scripts/install.sh",".github/workflows/release.yml"):
   lines=[s for s in (ROOT/rel).read_text().splitlines() if "cargo build --release" in s]
   self.assertTrue(lines,rel)
   for line in lines:self.assertNotIn("--no-default-features",line,(rel,line))
 def test_legacy_profile_is_explicit(self):
  self.assertIn("--no-default-features --features shared-terminal --locked",(ROOT/"packaging/RELEASE_README.md").read_text())
 def test_no_global_feature_or_runtime_auto_enable(self):
  s=(ROOT/"scripts/dev.sh").read_text();self.assertNotIn("CARGO_ENCODED_RUSTFLAGS",s);self.assertNotIn("--all-features",s)
if __name__=="__main__": unittest.main()
