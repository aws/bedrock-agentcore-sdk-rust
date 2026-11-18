"""Tests the sweeper function of bootstrap.yaml with a fake boto3. It needs no
credentials and deletes nothing."""

import os
import pathlib
import sys
import textwrap
import time
import types
import unittest

PREFIX = "rustsdk_ci_"
REPOSITORY = "aws/sdk"


class AwsError(Exception):
    """Has the shape of a botocore ClientError."""

    def __init__(self, code):
        super().__init__(code)
        self.response = {"Error": {"Code": code}}


def Denied(_operation):
    return AwsError("AccessDeniedException")


NOT_FOUND = AwsError("ResourceNotFoundException")


class Paginator:
    def __init__(self, pages):
        self.pages = pages

    def paginate(self, **_):
        if isinstance(self.pages, Exception):
            raise self.pages
        return self.pages


class FakeAws:
    """Stands in for the control-plane client. Any other call is an error."""

    def __init__(self, runtimes, deny=()):
        self.runtimes = runtimes  # name -> tags, or an error that the tag read raises
        self.deny = set(deny)
        self.delete_error = None
        self.state_after_conflict = "READY"  # a status, or an error that the re-read raises
        self.deleted_runtimes = []

    def get_paginator(self, operation):
        if operation in self.deny:
            return Paginator(Denied(operation))
        if operation == "list_agent_runtimes":
            runtimes = [
                {
                    "agentRuntimeName": name,
                    "agentRuntimeId": f"{name}-id",
                    "agentRuntimeArn": f"arn:runtime/{name}-id",
                    "status": "DELETING" if name.endswith("deleting") else "READY",
                }
                for name in self.runtimes
            ]
            # Two pages, to show that the sweeper reads past the first one.
            return Paginator([{"agentRuntimes": runtimes[:1]}, {"agentRuntimes": runtimes[1:]}])
        raise AssertionError(f"unexpected paginator {operation}")

    def list_tags_for_resource(self, resourceArn):
        tags = self.runtimes[resourceArn.removeprefix("arn:runtime/").removesuffix("-id")]
        if isinstance(tags, Exception):
            raise tags
        return {"tags": tags}

    def get_agent_runtime(self, agentRuntimeId):
        if isinstance(self.state_after_conflict, Exception):
            raise self.state_after_conflict
        return {"status": self.state_after_conflict}

    def delete_agent_runtime(self, agentRuntimeId):
        if self.delete_error:
            raise self.delete_error
        self.deleted_runtimes.append(agentRuntimeId)


def load_handler(aws):
    template = (pathlib.Path(__file__).parent / "bootstrap.yaml").read_text()
    code = template.split("# sweeper-begin")[1].split("# sweeper-end")[0]
    # The sweeper may create only this one client. It must not touch logs.
    clients = {"bedrock-agentcore-control": aws}
    sys.modules["boto3"] = types.SimpleNamespace(client=lambda service: clients[service])
    namespace = {}
    exec(textwrap.dedent(code), namespace)
    return namespace["handler"]


PAST, FUTURE = "1", str(int(time.time()) + 3600)
RUNTIMES = {
    f"{PREFIX}expired": {"repository": REPOSITORY, "expires-at": PAST},
    f"{PREFIX}live": {"repository": REPOSITORY, "expires-at": FUTURE},
    f"{PREFIX}expired_deleting": {"repository": REPOSITORY, "expires-at": PAST},
    f"{PREFIX}other_repo": {"repository": "someone/else", "expires-at": PAST},
    f"{PREFIX}untagged": {},
    f"{PREFIX}bad_expiry": {"repository": REPOSITORY, "expires-at": "soon"},
    "unrelated": {"repository": REPOSITORY, "expires-at": PAST},
}


class SweeperTest(unittest.TestCase):
    def setUp(self):
        os.environ.update(FIXTURE_PREFIX=PREFIX, FIXTURE_REPOSITORY=REPOSITORY)

    def test_deletes_only_expired_fixtures_of_this_repository(self):
        for dry_run in (False, True):
            aws = FakeAws(RUNTIMES)
            report = load_handler(aws)({"dry_run": dry_run}, None)
            self.assertEqual(report["delete_requested"], [f"{PREFIX}expired-id"])
            self.assertEqual(report["deleting"], [f"{PREFIX}expired_deleting-id"])
            self.assertEqual(len(report["kept"]), 4)
            self.assertEqual(aws.deleted_runtimes, [] if dry_run else [f"{PREFIX}expired-id"])

    def test_denied_calls_fail_the_run(self):
        delete_denied = FakeAws(RUNTIMES)
        delete_denied.delete_error = Denied("delete")
        cases = {
            "list": (FakeAws(RUNTIMES, deny=["list_agent_runtimes"]), AwsError, []),
            "tags": (FakeAws({f"{PREFIX}denied": Denied("tags"), **RUNTIMES}), RuntimeError, [f"{PREFIX}expired-id"]),
            "delete": (delete_denied, RuntimeError, []),
        }
        for name, (aws, error, deleted) in cases.items():
            with self.subTest(name), self.assertRaises(error):
                load_handler(aws)({}, None)
            self.assertEqual(aws.deleted_runtimes, deleted, name)

    def test_runtime_that_disappears_during_the_sweep_is_not_an_error(self):
        at_tag_read = FakeAws({f"{PREFIX}vanished": NOT_FOUND, **RUNTIMES})
        at_tag_read.state_after_conflict = NOT_FOUND
        at_delete = FakeAws(RUNTIMES)
        # The service reports a delete of a missing runtime as access denied.
        at_delete.delete_error = Denied("delete")
        at_delete.state_after_conflict = NOT_FOUND
        cases = {
            "tag read": (at_tag_read, [f"{PREFIX}vanished-id"], [f"{PREFIX}expired-id"]),
            "delete": (at_delete, [f"{PREFIX}expired-id"], []),
        }
        for name, (aws, gone, requested) in cases.items():
            report = load_handler(aws)({}, None)
            self.assertEqual((report["already_gone"], report["delete_requested"], report["errors"]), (gone, requested, []), name)


    def test_failed_delete_is_suppressed_only_when_the_runtime_is_now_deleting_or_gone(self):
        expired = f"{PREFIX}expired-id"
        # (state on re-read, deleting, already gone, fails)
        cases = [
            ("DELETING", [expired, f"{PREFIX}expired_deleting-id"], [], False),
            (NOT_FOUND, [f"{PREFIX}expired_deleting-id"], [expired], False),
            ("UPDATING", [f"{PREFIX}expired_deleting-id"], [], True),
            (Denied("get"), [f"{PREFIX}expired_deleting-id"], [], True),
        ]
        for state, deleting, gone, fails in cases:
            aws = FakeAws(RUNTIMES)
            aws.delete_error = AwsError("ConflictException")
            aws.state_after_conflict = state
            if fails:
                with self.assertRaises(RuntimeError, msg=state):
                    load_handler(aws)({}, None)
            else:
                report = load_handler(aws)({}, None)
                self.assertEqual((report["deleting"], report["already_gone"], report["errors"]), (deleting, gone, []), state)


if __name__ == "__main__":
    unittest.main()
