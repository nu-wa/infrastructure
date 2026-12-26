import unittest

from risk import assess, fix, security_report


def body(name, old, new, kind, file, notes=""):
    section = f"### Release Notes\n{notes}\n" if notes else ""
    return f"text\n<!-- update name={name} from={old} to={new} type={kind} file={file} -->\n{section}### Configuration\nbreaking\n"


class Risk(unittest.TestCase):
    def test_a_patch_of_an_app_is_low(self):
        level, text = assess(body("ghcr.io/hotio/bazarr", "1.6.3", "1.6.4", "patch", "flux/media/bazarr/deployment.yaml", "fixes"))
        self.assertEqual(level, "LOW")
        self.assertIn("deploys it", text)

    def test_a_major_login_upgrade_is_high(self):
        level, text = assess(body("ghcr.io/goauthentik/server", "2026.11.1", "2027.2.0", "major", "proxmox/infrastructure.tfvars.example"))
        self.assertEqual(level, "HIGH")
        self.assertIn("No release notes", text)
        self.assertIn("infra prod switch", text)

    def test_words_in_the_notes_raise_the_level_and_names_do_not_notify(self):
        level, text = assess(body("recyclarr", "8.0.0", "8.0.1", "patch", "flux/media/setup/cron.yaml", "Breaking: thanks @someone"))
        self.assertEqual(level, "MEDIUM")
        self.assertNotIn("@someone", text)

    def test_other_pull_requests_are_left_alone(self):
        self.assertIsNone(assess("a normal pull request"))


def commit(message, parents=1):
    return {"sha": "a" * 40, "commit": {"message": message}, "parents": [{}] * parents}


class Security(unittest.TestCase):
    def test_what_counts(self):
        self.assertTrue(fix(commit("[Backport release-26.11] openssl: 3.0.1 -> 3.0.2\n\nFixes CVE-2026-1234"))[0])
        self.assertTrue(fix(commit("linux_6_18: 6.18.1 -> 6.18.2"))[0])
        self.assertFalse(fix(commit("gimp: fix CVE-2026-1"))[0])
        self.assertIsNone(fix(commit("openssl: tidy up")))
        self.assertIsNone(fix(commit("linux-firmware: 1 -> 2")))
        self.assertIsNone(fix(commit("Merge: openssl security", parents=2)))

    def test_names_do_not_notify_and_the_head_says_how_many(self):
        report = security_report([fix(commit("sudo: security fix by @someone"))], "1" * 40, "2" * 40, True)
        self.assertIn("1 fixes", report)
        self.assertNotIn("@someone", report)
        self.assertIn("nothing urgent", security_report([], "1" * 40, "2" * 40, True))


if __name__ == "__main__":
    unittest.main()
