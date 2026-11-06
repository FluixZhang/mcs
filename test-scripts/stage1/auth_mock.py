#!/usr/bin/env python3
"""Isolated stage1 mock. Never deploy as production auth."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        valid=(self.path=='/api/session/verify' and self.headers.get('Cookie')=='auth_session=stage1' and self.headers.get('X-App-Client-ID')=='mcs-stage1')
        body=json.dumps({'valid':True,'sub':'stage1','username':'stage1','roles':['admin']} if valid else {'error':'unauthorized'}).encode()
        self.send_response(200 if valid else 401); self.send_header('Content-Type','application/json'); self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self,*args): pass # Do not log session material.
ThreadingHTTPServer(('0.0.0.0',8090),Handler).serve_forever()
