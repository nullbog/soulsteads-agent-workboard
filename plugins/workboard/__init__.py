"""Read Agent Workboard through its authenticated HTTP observer API."""
import http.client
import json
import re
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


_KEY_ENV = 'WORKBOARD_HERMES_TOKEN'
_MAX_RESPONSE_BYTES = 1024 * 1024
_SOCKET_TIMEOUT_SECONDS = 5
_PROJECT = r'[A-Z]{1,16}'
_ISSUE = _PROJECT + r'-[1-9][0-9]{0,18}'


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _read_secret():
    from agent.secret_scope import get_secret

    return get_secret(_KEY_ENV)


def _connection(ctx):
    url = ctx.get_config('url', '')
    if not isinstance(url, str) or not re.fullmatch(r'https?://[A-Za-z0-9.\-:\[\]]+/?', url):
        return None
    try:
        parsed = urlsplit(url)
        host, port = parsed.hostname, parsed.port
    except ValueError:
        return None
    if not host or parsed.netloc.endswith(':') or port == 0:
        return None
    if parsed.scheme == 'http' and host not in {'localhost', '127.0.0.1', '::1'}:
        return None
    try:
        token = _read_secret()
    except RuntimeError:
        return None  # Hermes did not bind an active credential scope.
    if not isinstance(token, str) or not re.fullmatch(r'[\x21-\x7e]+', token):
        return None
    return url.rstrip('/'), token


def _error(code, message, **details):
    return json.dumps({'ok': False, 'error': {'code': code, 'message': message, **details}})


def _invalid_constant(value):
    raise ValueError('Invalid JSON constant')


def _get(connection, path):
    url, token = connection
    opener = build_opener(ProxyHandler({}), _NoRedirect())
    request = Request(url + path, headers={'Accept': 'application/json',
                                           'Authorization': f'Bearer {token}'}, method='GET')
    try:
        with opener.open(request, timeout=_SOCKET_TIMEOUT_SECONDS) as response:
            if response.status != 200 or response.headers.get_content_type() != 'application/json':
                return _error('response', 'Expected a Workboard JSON observation.')
            body = response.read(_MAX_RESPONSE_BYTES + 1)
    except HTTPError as exc:
        status = exc.code
        exc.close()
        return _error('http', f'Workboard returned HTTP {status}.', status=status)
    except (URLError, OSError, http.client.HTTPException, ValueError):
        return _error('transport', 'Could not read the configured Workboard server.')
    if len(body) > _MAX_RESPONSE_BYTES:
        return _error('response', 'Workboard response exceeded the 1 MiB limit.')
    try:
        data = json.loads(body, parse_constant=_invalid_constant)
        if not isinstance(data, dict):
            raise ValueError('Expected an object')
        return json.dumps({'ok': True, 'result': data}, allow_nan=False)
    except (ValueError, RecursionError):
        return _error('response', 'Workboard did not return a valid JSON observation.')


def register(ctx):
    def available():
        return _connection(ctx) is not None

    def add(name, field, pattern, route, description, field_description):
        def handle(args, **_):
            value = args.get(field) if isinstance(args, dict) and args.keys() == {field} else None
            if not isinstance(value, str) or not re.fullmatch(pattern, value):
                return _error('invalid', f'Provide only a valid Workboard {field}.')
            connection = _connection(ctx)
            if connection is None:
                return _error('configuration', 'Configure a Workboard HTTPS origin (HTTP only on localhost) and a profile token.')
            return _get(connection, route + value)

        ctx.register_tool(
            name=name, toolset='workboard', handler=handle, check_fn=available,
            schema={'name': name, 'description': description, 'parameters': {
                'type': 'object', 'properties': {field: {
                    'type': 'string', 'pattern': f'^{pattern}$', 'description': field_description,
                }},
                'required': [field], 'additionalProperties': False,
            }},
        )

    add('workboard_overview', 'project', _PROJECT, '/api/overview?project=',
        'Read a Workboard project snapshot, including its issues, sprints and recent activity.',
        'Exact uppercase Workboard project key, e.g. AG.')
    add('workboard_issue_get', 'key', _ISSUE, '/api/issues/',
        'Read a Workboard issue, including its links, blockers, children and recent history.',
        'Exact Workboard issue key, e.g. AG-42.')
