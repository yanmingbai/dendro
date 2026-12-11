#!/usr/bin/env python3
"""M0 portal probe: Screenshot / ScreenCast behavior on COSMIC (subscribe-before-call)."""
import sys, time, json, threading
from gi.repository import Gio, GLib

BUS = 'org.freedesktop.portal.Desktop'
OBJ = '/org/freedesktop/portal/desktop'
REQ_IFACE = 'org.freedesktop.portal.Request'
SESS_IFACE = 'org.freedesktop.portal.Session'
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
uniq = conn.get_unique_name().lstrip(':').replace('.', '_')
T0 = time.monotonic()

def ts():
    return round((time.monotonic() - T0) * 1000, 1)

def plain(v):
    return v.unpack() if hasattr(v, 'unpack') else v

def emit(kind, **kw):
    kw = {'ts': ts(), 'event': kind, **kw}
    print(json.dumps(kw, ensure_ascii=False), flush=True)

def call(iface, method, params, timeout=10000):
    res = conn.call_sync(BUS, OBJ, iface, method, params, None,
                         Gio.DBusCallFlags.NONE, timeout, None)
    return res.unpack()

def expected_req(token):
    return f'/org/freedesktop/portal/desktop/request/{uniq}/{token}'

def request_flow(iface, method, sig, args, token, timeout_s, label):
    """Subscribe to Response on predicted path BEFORE calling. Returns (handle, code, results)."""
    req_path = expected_req(token)
    box = {'got': False}
    loop = GLib.MainLoop()
    def on_sig(c, sender, path, iface_s, signal, params):
        if path == req_path and signal == 'Response':
            box['code'], box['results'] = params.unpack()
            box['got'] = True
            loop.quit()
    sub = conn.signal_subscribe(BUS, REQ_IFACE, 'Response', req_path, None,
                                Gio.DBusSignalFlags.NONE, on_sig)
    try:
        t_call = time.monotonic()
        (handle,) = call(iface, method, GLib.Variant(sig, args), 5000)
        emit(f'{label}.called', request=handle, predicted=req_path,
             predicted_ok=(handle == req_path),
             call_ms=round((time.monotonic() - t_call) * 1000, 1))
    except Exception as e:
        emit(f'{label}.call_err', err=str(e))
        conn.signal_unsubscribe(sub)
        return None, None, None
    timer = threading.Timer(timeout_s, loop.quit)
    timer.start()
    if not box['got']:
        loop.run()
    timer.cancel()
    conn.signal_unsubscribe(sub)
    if not box['got']:
        emit(f'{label}.timeout', timeout_s=timeout_s)
        close_request(req_path)
        return handle, None, None
    results = {k: plain(v) for k, v in (box['results'] or {}).items()}
    emit(f'{label}.response', code=box['code'], results=results)
    return handle, box['code'], results

def close_request(req_path):
    try:
        conn.call_sync(BUS, req_path, REQ_IFACE, 'Close', None, None,
                       Gio.DBusCallFlags.NONE, 3000, None)
        emit('request.closed', path=req_path)
    except Exception as e:
        emit('request.close_err', path=req_path, err=str(e))

def close_session(sess_path):
    try:
        conn.call_sync(BUS, sess_path, SESS_IFACE, 'Close', None, None,
                       Gio.DBusCallFlags.NONE, 3000, None)
        emit('session.closed', path=sess_path)
    except Exception as e:
        emit('session.close_err', path=sess_path, err=str(e))

def probe_props(iface):
    try:
        (props,) = call('org.freedesktop.DBus.Properties', 'GetAll',
                        GLib.Variant('(s)', (iface,)), 5000)
        emit('props', iface=iface, **{k: plain(v) for k, v in props.items()})
    except Exception as e:
        emit('props_err', iface=iface, err=str(e))

def screenshot(interactive, timeout_s):
    token = f"shot_{int(time.time()*1000)}"
    opts = {
        'handle_token': GLib.Variant('s', token),
        'interactive': GLib.Variant('b', interactive),
    }
    request_flow('org.freedesktop.portal.Screenshot', 'Screenshot',
                 '(sa{sv})', ('', opts), token, timeout_s,
                 'screenshot' + ('.interactive' if interactive else '.noninteractive'))

def screencast(timeout_s, use_restore_token=None):
    stoken = f"sess_{int(time.time()*1000)}"
    htoken = f"cs_{int(time.time()*1000)}"
    opts = {
        'handle_token': GLib.Variant('s', htoken),
        'session_handle_token': GLib.Variant('s', stoken),
    }
    _, code, results = request_flow('org.freedesktop.portal.ScreenCast', 'CreateSession',
                                    '(a{sv})', (opts,), htoken, timeout_s, 'cast.create')
    if code != 0 or not results:
        return
    sess = results.get('session_handle')
    emit('cast.session', session=sess,
         predicted_ok=(sess == f'/org/freedesktop/portal/desktop/session/{uniq}/{stoken}'))
    stoken2 = f"ss_{int(time.time()*1000)}"
    sopts = {
        'handle_token': GLib.Variant('s', stoken2),
        'types': GLib.Variant('u', 1),
        'multiple': GLib.Variant('b', False),
        'cursor_mode': GLib.Variant('u', 2),
        'persist_mode': GLib.Variant('u', 2),
    }
    if use_restore_token:
        sopts['restore_token'] = GLib.Variant('s', use_restore_token)
    _, code, _ = request_flow('org.freedesktop.portal.ScreenCast', 'SelectSources',
                              '(oa{sv})', (sess, sopts), stoken2, timeout_s, 'cast.select')
    if code != 0:
        close_session(sess); return
    htoken3 = f"st_{int(time.time()*1000)}"
    popts = {'handle_token': GLib.Variant('s', htoken3)}
    _, code, results = request_flow('org.freedesktop.portal.ScreenCast', 'Start',
                                    '(osa{sv})', (sess, '', popts), htoken3,
                                    timeout_s, 'cast.start')
    if code == 0 and results:
        streams = results.get('streams') or []
        emit('cast.streams', restore_token=results.get('restore_token'),
             count=len(streams),
             items=[{'node_id': s[0], 'props': {k: plain(v) for k, v in s[1].items()}}
                    for s in streams])
    close_session(sess)

def remote_desktop(timeout_s):
    stoken = f"rds_{int(time.time()*1000)}"
    htoken = f"rdc_{int(time.time()*1000)}"
    opts = {
        'handle_token': GLib.Variant('s', htoken),
        'session_handle_token': GLib.Variant('s', stoken),
    }
    _, code, results = request_flow('org.freedesktop.portal.RemoteDesktop', 'CreateSession',
                                    '(a{sv})', (opts,), htoken, timeout_s, 'rd.create')
    if code != 0 or not results:
        return
    sess = results.get('session_handle')
    emit('rd.session', session=sess)
    dtoken = f"rdd_{int(time.time()*1000)}"
    dopts = {
        'handle_token': GLib.Variant('s', dtoken),
        'types': GLib.Variant('u', 3),
        'persist_mode': GLib.Variant('u', 0),
    }
    _, code, _ = request_flow('org.freedesktop.portal.RemoteDesktop', 'SelectDevices',
                              '(oa{sv})', (sess, dopts), dtoken, timeout_s, 'rd.select')
    if code != 0:
        close_session(sess); return
    stoken2 = f"rds2_{int(time.time()*1000)}"
    sopts = {'handle_token': GLib.Variant('s', stoken2)}
    _, code, results = request_flow('org.freedesktop.portal.RemoteDesktop', 'Start',
                                    '(osa{sv})', (sess, '', sopts), stoken2,
                                    timeout_s, 'rd.start')
    if code == 0 and results is not None:
        emit('rd.start_results', devices=plain(results.get('devices')),
             restore_token=plain(results.get('restore_token')))
        try:
            res, fds = conn.call_with_unix_fd_list_sync(
                BUS, OBJ, 'org.freedesktop.portal.RemoteDesktop', 'ConnectToEIS',
                GLib.Variant('(oa{sv})', (sess, {})), None,
                Gio.DBusCallFlags.NONE, 5000, None, None)
            idx = res.unpack()[0]
            import os as _os, stat as _stat
            fd = fds.get(idx) if fds is not None else None
            st = _os.fstat(fd)
            emit('rd.eis_fd', idx=idx, fd=fd, is_socket=_stat.S_ISSOCK(st.st_mode),
                 mode=oct(st.st_mode))
        except Exception as e:
            emit('rd.eis_err', err=str(e))
    close_session(sess)

if __name__ == '__main__':
    cmd = sys.argv[1] if len(sys.argv) > 1 else 'props'
    arg = 6.0
    if len(sys.argv) > 2:
        try: arg = float(sys.argv[2])
        except ValueError: pass
    if cmd == 'props':
        probe_props('org.freedesktop.portal.Screenshot')
        probe_props('org.freedesktop.portal.ScreenCast')
        probe_props('org.freedesktop.portal.RemoteDesktop')
    elif cmd == 'shot':
        screenshot(interactive=False, timeout_s=arg)
    elif cmd == 'shot-interactive':
        screenshot(interactive=True, timeout_s=arg)
    elif cmd == 'cast':
        rt = sys.argv[3] if len(sys.argv) > 3 and sys.argv[3] not in ('-', '') else None
        screencast(timeout_s=arg, use_restore_token=rt)
    elif cmd == 'rd':
        remote_desktop(timeout_s=arg)
