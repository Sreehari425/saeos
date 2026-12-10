#!/usr/bin/env python3
"""Deterministic regressions for the SSH integration harness's absence probe."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import MagicMock, patch

spec = importlib.util.spec_from_file_location("ssh_test", Path(__file__).with_name("ssh-test.py"))
ssh = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ssh)


class ProbeTests(unittest.TestCase):
    def setUp(self):
        self.now = 0.0
        self.clock = patch.object(ssh.time, "monotonic", side_effect=lambda: self.now)
        self.clock.start()
        self.addCleanup(self.clock.stop)

    def connection(self, outcome):
        connection = MagicMock()
        connection.__enter__.return_value = connection

        def receive(_):
            if isinstance(outcome, TimeoutError):
                self.now += connection.settimeout.call_args.args[0]
            if isinstance(outcome, Exception):
                raise outcome
            return outcome

        connection.recv.side_effect = receive
        return connection

    def test_cold_forwarder_timeout_retries_with_fresh_connection(self):
        # libslirp accepts locally before ARP/SYN completes in the guest.
        stalled = self.connection(TimeoutError())
        refused = self.connection(b"")
        with patch.object(ssh.socket, "create_connection", side_effect=[stalled, refused]) as connect:
            ssh.no_ssh(2222)
        self.assertEqual(connect.call_count, 2)
        stalled.__exit__.assert_called_once()
        refused.__exit__.assert_called_once()

    def test_silence_never_proves_absence_and_has_total_deadline(self):
        stalled = self.connection(TimeoutError())
        with patch.object(ssh.socket, "create_connection", return_value=stalled) as connect:
            with self.assertRaisesRegex(AssertionError, "without.*closure"):
                ssh.no_ssh(2222)
        self.assertEqual(self.now, 8)
        self.assertEqual(connect.call_count, 4)
        self.assertEqual(stalled.__exit__.call_count, 4)

    def test_listener_after_initial_timeout_is_rejected(self):
        with patch.object(ssh.socket, "create_connection", side_effect=[
            self.connection(TimeoutError()), self.connection(b"SSH-2.0-SaeOS\r\n")
        ]):
            with self.assertRaisesRegex(AssertionError, "unexpected.*listener"):
                ssh.no_ssh(2222)

    def test_fragmented_banner_and_non_ssh_data_are_rejected(self):
        for data in [b"S", b"SSH-", b"other service"]:
            with self.subTest(data=data), patch.object(
                ssh.socket, "create_connection", return_value=self.connection(data)
            ):
                with self.assertRaisesRegex(AssertionError, "unexpected.*listener"):
                    ssh.no_ssh(2222)

    def test_eof_reset_and_refusal_prove_closure(self):
        for outcome in [b"", ConnectionResetError()]:
            with self.subTest(outcome=outcome), patch.object(
                ssh.socket, "create_connection", return_value=self.connection(outcome)
            ) as connect:
                ssh.no_ssh(2222)
                connect.assert_called_once()
        with patch.object(ssh.socket, "create_connection", side_effect=ConnectionRefusedError()):
            ssh.no_ssh(2222)

    def test_connect_timeout_is_retried(self):
        def connect(*args, **kwargs):
            if self.now == 0:
                self.now += kwargs["timeout"]
                raise TimeoutError()
            return self.connection(ConnectionResetError())

        with patch.object(ssh.socket, "create_connection", side_effect=connect) as create:
            ssh.no_ssh(2222)
        self.assertEqual(create.call_count, 2)

    def test_receive_budget_includes_time_spent_connecting(self):
        connections = []

        def connect(*args, **kwargs):
            self.now += kwargs["timeout"]
            connection = self.connection(TimeoutError())
            connections.append(connection)
            return connection

        with patch.object(ssh.socket, "create_connection", side_effect=connect):
            with self.assertRaisesRegex(AssertionError, "without.*closure"):
                ssh.no_ssh(2222)
        self.assertEqual(self.now, 8)
        self.assertEqual(len(connections), 2)

    def test_unexpected_socket_errors_are_not_swallowed(self):
        with patch.object(ssh.socket, "create_connection", side_effect=PermissionError()):
            with self.assertRaises(PermissionError):
                ssh.no_ssh(2222)

    def test_last_receive_is_capped_by_remaining_budget(self):
        delays = iter([1.5, 1.5, 0.25])
        connections = []

        def connect(*args, **kwargs):
            self.now += next(delays)
            connection = self.connection(TimeoutError())
            connections.append(connection)
            return connection

        with patch.object(ssh.socket, "create_connection", side_effect=connect):
            with self.assertRaisesRegex(AssertionError, "without.*closure"):
                ssh.no_ssh(2222)
        connections[-1].settimeout.assert_called_once_with(0.75)
        self.assertEqual(self.now, 8)

    def test_connect_finishing_after_deadline_closes_without_reading(self):
        connection = self.connection(b"")

        def connect(*args, **kwargs):
            self.now = 8
            return connection

        with patch.object(ssh.socket, "create_connection", side_effect=connect):
            with self.assertRaisesRegex(AssertionError, "without.*closure"):
                ssh.no_ssh(2222)
        connection.recv.assert_not_called()
        connection.__exit__.assert_called_once()


if __name__ == "__main__":
    unittest.main()
