import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';
import Cairo from 'cairo';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE = `<node><interface name="org.directscreenshot.Overview">
<method name="StartIfOverview"><arg type="b" direction="in" name="clipboard"/><arg type="b" direction="in" name="save"/><arg type="b" direction="out" name="started"/></method>
</interface></node>`;

export default class DirectScreenshotOverview extends Extension {
    enable() {
        this._busy = false;
        this._enabled = true;
        this._actions = new Set();
        this._dbus = Gio.DBusExportedObject.wrapJSObject(IFACE, this);
        this._dbus.export(Gio.DBus.session, '/org/directscreenshot/Overview');
        this._allowPrint();
        this._timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 2, () => {
            this._allowPrint();
            return GLib.SOURCE_CONTINUE;
        });
    }

    disable() {
        this._enabled = false;
        if (this._timer) GLib.source_remove(this._timer);
        this._timer = null;
        for (const action of this._actions)
            Main.wm.allowKeybinding(Meta.external_binding_name_for_action(action), Shell.ActionMode.NORMAL);
        this._actions.clear();
        this._dbus.unexport();
        this._dbus = null;
        this._cleanup();
    }

    _allowPrint() {
        const mode = Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW | Shell.ActionMode.POPUP;
        for (const code of [107, 218]) {
            const action = global.display.get_keybinding_action(code, 0);
            if (!action)
                continue;
            Main.wm.allowKeybinding(Meta.external_binding_name_for_action(action), mode);
            if (!this._actions.has(action)) {
                this._actions.add(action);
                console.log(`Direct Screenshot: Print action ${action} enabled in overview`);
            }
        }
    }

    StartIfOverview(clipboard, save) {
        if (!Main.overview.visible)
            return false;
        if (!this._busy)
            this._capture(clipboard, save);
        return true;
    }

    async _capture(clipboard, save) {
        if (this._busy)
            return;
        this._busy = true;
        try {
            const stream = Gio.MemoryOutputStream.new_resizable();
            await new Shell.Screenshot().screenshot(false, stream);
            stream.close(null);
            if (!this._enabled) {
                this._busy = false;
                return;
            }
            const path = GLib.build_filenamev([GLib.get_user_runtime_dir(),
                `direct-screenshot-${GLib.uuid_string_random()}.png`]);
            GLib.file_set_contents(path, stream.steal_as_bytes().get_data());
            this._path = path;
            this._clipboard = clipboard;
            this._save = save;
            this._select();
        } catch (error) {
            console.error(`Direct Screenshot: ${error}`);
            this._cleanup();
        }
    }

    _select() {
        const [width, height] = global.display.get_size();
        let start = null;
        let end = null;
        const actor = new St.DrawingArea({reactive: true, can_focus: true,
            x: 0, y: 0, width, height});
        this._actor = actor;
        Main.uiGroup.add_child(actor);
        actor.connect('repaint', area => {
            const cr = area.get_context();
            cr.setSourceRGBA(0, 0, 0, 0.30);
            cr.paint();
            if (start && end) {
                const x = Math.min(start[0], end[0]);
                const y = Math.min(start[1], end[1]);
                const w = Math.abs(start[0] - end[0]);
                const h = Math.abs(start[1] - end[1]);
                cr.setOperator(Cairo.Operator.CLEAR);
                cr.rectangle(x, y, w, h);
                cr.fill();
                cr.setOperator(Cairo.Operator.OVER);
                cr.setSourceRGBA(0.25, 0.65, 1, 0.95);
                cr.setLineWidth(2);
                cr.rectangle(x, y, w, h);
                cr.stroke();
            }
            cr.$dispose();
        });
        actor.connect('captured-event', (_actor, event) => {
            const type = event.type();
            if (type === Clutter.EventType.KEY_PRESS && event.get_key_symbol() === Clutter.KEY_Escape) {
                this._cleanup();
            } else if (type === Clutter.EventType.BUTTON_PRESS) {
                if (event.get_button() === 3)
                    this._cleanup();
                else if (event.get_button() === 1) {
                    start = event.get_coords();
                    end = start;
                    actor.queue_repaint();
                }
            } else if (type === Clutter.EventType.MOTION && start) {
                end = event.get_coords();
                actor.queue_repaint();
            } else if (type === Clutter.EventType.BUTTON_RELEASE && event.get_button() === 1 && start) {
                end = event.get_coords();
                const rect = [Math.round(Math.min(start[0], end[0])),
                    Math.round(Math.min(start[1], end[1])),
                    Math.round(Math.abs(start[0] - end[0])),
                    Math.round(Math.abs(start[1] - end[1]))];
                if (rect[2] > 2 && rect[3] > 2)
                    this._finish(rect, width, height);
                else
                    this._cleanup();
            }
            return Clutter.EVENT_STOP;
        });
        this._grab = Main.pushModal(actor, {actionMode: Shell.ActionMode.SYSTEM_MODAL});
        if (!this._grab) {
            this._cleanup();
            throw new Error('Could not grab input for area selection');
        }
        actor.grab_key_focus();
        actor.set_cursor_type(Clutter.CursorType.CROSSHAIR);
    }

    _finish(rect, width, height) {
        const path = this._path;
        this._path = null;
        this._cleanup();
        try {
            const executable = GLib.build_filenamev([GLib.get_home_dir(), '.local', 'bin', 'direct-screenshot']);
            const args = [executable, '--overview-capture', path,
                ...rect.map(String), String(width), String(height)];
            if (!this._clipboard) args.push('--no-clipboard');
            if (!this._save) args.push('--no-save');
            const process = Gio.Subprocess.new(args, Gio.SubprocessFlags.STDERR_PIPE);
            process.communicate_utf8_async(null, null, (proc, result) => {
                try {
                    const [, , stderr] = proc.communicate_utf8_finish(result);
                    if (!proc.get_successful())
                        console.error(`Direct Screenshot: ${stderr}`);
                } catch (error) {
                    console.error(`Direct Screenshot: ${error}`);
                } finally {
                    try { GLib.unlink(path); } catch (_) {}
                }
            });
        } catch (error) {
            try { GLib.unlink(path); } catch (_) {}
            console.error(`Direct Screenshot: ${error}`);
        }
    }

    _cleanup() {
        if (this._grab) {
            Main.popModal(this._grab);
            this._grab = null;
        }
        if (this._actor) {
            this._actor.destroy();
            this._actor = null;
        }
        if (this._path) {
            try { GLib.unlink(this._path); } catch (_) {}
            this._path = null;
        }
        this._busy = false;
    }
}
