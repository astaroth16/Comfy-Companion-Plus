(function () {
  class CompanionSocket {
    constructor() {
      this.handlers = new Map();
      this.ws = null;
      this.reconnectTimer = null;
      this.backoffMs = 1500;
      this.destroyed = false;
      this.connect();
      window.addEventListener('pagehide', () => this.destroy());
    }

    connect() {
      if (this.destroyed) return;
      if (this.reconnectTimer) {
        clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;
      }
      if (this.ws && (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)) {
        return;
      }

      const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
      const host = location.host || '127.0.0.1:3800';
      const ws = new WebSocket(`${proto}//${host}/ws`);
      this.ws = ws;

      ws.addEventListener('open', () => {
        if (this.ws !== ws || this.destroyed) return;
        this.backoffMs = 1500;
        this.emit('ws:open', {});
      });

      ws.addEventListener('message', (ev) => {
        if (this.ws !== ws || this.destroyed) return;
        try {
          const msg = JSON.parse(ev.data);
          if (msg && msg.type) {
            this.emit(msg.type, msg.payload);
          }
        } catch {}
      });

      ws.addEventListener('close', () => {
        if (this.ws !== ws) return;
        this.ws = null;
        this.emit('ws:close', {});
        if (!this.destroyed && !this.reconnectTimer) {
          const delay = this.backoffMs;
          this.backoffMs = Math.min(15000, Math.round(this.backoffMs * 1.6));
          this.reconnectTimer = setTimeout(() => {
            this.reconnectTimer = null;
            this.connect();
          }, delay);
        }
      });

      ws.addEventListener('error', () => {
        if (this.ws !== ws) return;
        try {
          ws.close();
        } catch {}
      });
    }

    on(type, fn) {
      if (!this.handlers.has(type)) {
        this.handlers.set(type, new Set());
      }
      this.handlers.get(type).add(fn);
    }

    off(type, fn) {
      const set = this.handlers.get(type);
      if (set) set.delete(fn);
    }

    emit(type, payload) {
      const set = this.handlers.get(type);
      if (set) {
        for (const fn of set) {
          try {
            fn(payload);
          } catch (e) {
            console.error(e);
          }
        }
      }
    }

    destroy() {
      this.destroyed = true;
      if (this.reconnectTimer) {
        clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;
      }
      if (this.ws) {
        const ws = this.ws;
        this.ws = null;
        try {
          ws.close();
        } catch {}
      }
      this.handlers.clear();
    }
  }

  window.companionBus = new CompanionSocket();
})();
