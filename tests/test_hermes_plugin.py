"""Native plugin contract tests; run with Python's unittest discovery."""
import importlib.util
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch


PLUGIN = Path(__file__).resolve().parents[1] / 'plugins/workboard/__init__.py'


class WorkboardPluginTest(unittest.TestCase):
    def setUp(self):
        self.assertTrue(PLUGIN.is_file(), 'native Workboard plugin is missing')
        spec = importlib.util.spec_from_file_location('workboard_plugin', PLUGIN)
        assert spec is not None and spec.loader is not None
        self.plugin = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.plugin)
        self.requests = []
        self.status = 200
        self.body = b'{"fixture": true}'
        self.headers = {'Content-Type': 'application/json'}
        fixture = self

        class Board(BaseHTTPRequestHandler):
            def do_GET(self):
                fixture.requests.append((self.path, self.headers.get('Authorization')))
                self.send_response(fixture.status)
                for name, value in fixture.headers.items():
                    self.send_header(name, value)
                self.end_headers()
                self.wfile.write(fixture.body)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(('127.0.0.1', 0), Board)
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.url = f'http://127.0.0.1:{server.server_port}'
        self.secret = 'synthetic-viewer-credential'
        self.tools = {}
        self.plugin.register(SimpleNamespace(
            get_config=lambda key, default=None: self.url if key == 'url' else default,
            register_tool=lambda **spec: self.tools.update({spec['name']: spec}),
        ))

    def call(self, name, args):
        with patch.object(self.plugin, '_read_secret', side_effect=lambda: self.secret):
            return json.loads(self.tools[name]['handler'](args))

    def test_native_tools_read_only_observer_routes(self):
        self.assertEqual(set(self.tools), {'workboard_overview', 'workboard_issue_get'})
        for name, args in (
            ('workboard_overview', {'project': 'AG'}),
            ('workboard_issue_get', {'key': 'AG-1'}),
        ):
            with self.subTest(name=name):
                self.assertEqual(self.call(name, args), {'ok': True, 'result': {'fixture': True}})
        self.assertEqual(self.requests, [
            ('/api/overview?project=AG', f'Bearer {self.secret}'),
            ('/api/issues/AG-1', f'Bearer {self.secret}'),
        ])

    def test_bad_arguments_never_reach_workboard(self):
        for args in ({}, {'key': 'AG-1', 'op': 'issue_claim'}, {'key': '../session'},
                     {'key': 'AG-1?before=2'}, {'key': 1}, {'key': 'ag-1'}):
            with self.subTest(args=args):
                self.assertEqual(self.call('workboard_issue_get', args)['error']['code'], 'invalid')
        self.assertFalse(self.requests)

    def test_missing_or_nonlocal_cleartext_config_never_sends_credential(self):
        name, args = 'workboard_issue_get', {'key': 'AG-1'}
        secret = self.secret
        assert secret is not None
        for self.url, self.secret in [('', secret), (self.url, None),
                                      ('http://workboard.example', secret),
                                      ('https://user@workboard.example', secret),
                                      (self.url + '/api', secret), (self.url + '?mode=x', secret),
                                      (self.url, secret + '\r\nx: y')]:
            with self.subTest(url=self.url):
                with patch.object(self.plugin, '_read_secret', return_value=self.secret):
                    self.assertFalse(self.tools[name]['check_fn']())
                self.assertEqual(self.call(name, args)['error']['code'], 'configuration')
        self.assertFalse(self.requests)

    def test_redirects_are_not_followed(self):
        self.status = 302
        self.headers['Location'] = self.url + '/elsewhere'
        self.assertEqual(self.call('workboard_issue_get', {'key': 'AG-1'})['error']['code'], 'http')
        self.assertEqual(len(self.requests), 1)

    def test_http_errors_do_not_echo_response_body(self):
        self.status = 401
        self.body = json.dumps({'echo': self.secret}).encode()
        result = self.call('workboard_overview', {'project': 'AG'})
        self.assertEqual(result['error']['status'], 401)
        self.assertNotIn(self.secret, json.dumps(result))

    def test_invalid_and_oversize_responses_fail_closed(self):
        with patch.object(self.plugin, '_MAX_RESPONSE_BYTES', 128):
            for body in (b'not JSON', b'[]', b'{"number": NaN}', b' ' * 129):
                with self.subTest(body=body):
                    self.body = body
                    self.assertEqual(self.call('workboard_issue_get', {'key': 'AG-1'})['error']['code'],
                                     'response')
