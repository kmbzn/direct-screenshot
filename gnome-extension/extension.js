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
<method name="Capture"><arg type="s" direction="in" name="destination"/></method>
<method name="CaptureArea"><arg type="s" direction="in" name="destination"/><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/><arg type="i" direction="in" name="width"/><arg type="i" direction="in" name="height"/></method>
<method name="CaptureSelection"><arg type="s" direction="in" name="destination"/><arg type="b" direction="out" name="captured"/></method>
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
        this._restoreFilter?.();
        if (this._timer) GLib.source_remove(this._timer);
        this._timer = null;
        for (const action of this._actions)
            Main.wm.allowKeybinding(Meta.external_binding_name_for_action(action), Shell.ActionMode.NORMAL);
        this._actions.clear();
        this._dbus.unexport();
        this._dbus = null;
        this._closeSelection();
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

    // The Shell starts a launch sequence for every custom shortcut, but
    // gsd-media-keys does not pass its token on, so the busy cursor would stay
    // until the sequence times out. Real app launches have a name; skip those.
    _finishShortcutLaunch() {
        for (const sequence of Shell.WindowTracker.get_default().get_startup_sequences()) {
            if (!sequence.get_completed() && !sequence.get_name() && !sequence.get_application_id())
                sequence.complete();
        }
    }

    StartIfOverview(clipboard, save) {
        this._finishShortcutLaunch();
        if (!Main.overview.visible)
            return false;
        this._captureOverview(clipboard, save);
        return true;
    }

    CaptureAsync([destination], invocation) {
        return this._reply(invocation, async () => {
            this._write(destination, await this._unfilteredScreenshot());
            return null;
        });
    }

    CaptureAreaAsync([destination, ...rect], invocation) {
        return this._reply(invocation, async () => {
            this._write(destination, await this._unfilteredScreenshot(this._stageRect(...rect)));
            return null;
        });
    }

    CaptureSelectionAsync([destination], invocation) {
        return this._reply(invocation, async () => {
            const bytes = await this._captureSelection();
            if (bytes)
                this._write(destination, bytes);
            return new GLib.Variant('(b)', [bytes !== null]);
        });
    }

    async _reply(invocation, handler) {
        this._finishShortcutLaunch();
        try {
            invocation.return_value(await handler());
        } catch (error) {
            invocation.return_dbus_error('org.directscreenshot.Error.Capture', String(error));
        }
    }

    _write(path, bytes) {
        GLib.file_set_contents(path, bytes.get_data());
    }

    // Clamp to the stage, which spans all monitors.
    _stageRect(x, y, width, height) {
        const [stageWidth, stageHeight] = global.display.get_size();
        const left = Math.max(x, 0);
        const top = Math.max(y, 0);
        const right = Math.min(x + width, stageWidth);
        const bottom = Math.min(y + height, stageHeight);
        if (right <= left || bottom <= top)
            throw new Error('Capture rectangle falls outside the screen');
        return [left, top, right - left, bottom - top];
    }

    // Resolves to null when the selection is cancelled or already running.
    async _captureSelection() {
        if (this._busy)
            return null;
        this._busy = true;
        try {
            const rect = await this._select();
            if (!rect || !this._enabled)
                return null;
            return await this._unfilteredScreenshot(this._stageRect(...rect));
        } finally {
            this._closeSelection();
            this._busy = false;
        }
    }

    async _unfilteredScreenshot(rect = null) {
        if (this._capturing)
            throw new Error('A screenshot is already in progress');
        this._capturing = true;
        const stream = Gio.MemoryOutputStream.new_resizable();
        try {
            // Work on the actual Shell effect, not asynchronously delivered
            // GSettings. Screenshot paints the stage with this effect disabled.
            const filter = Extension.lookupByUUID('colorblind-filters-advanced@amyp.codeberg.org');
            const effect = filter?.filter_manager?.effect_target?.current_effect;
            if (effect?.get_enabled()) {
                effect.set_enabled(false);
                this._restoreFilter = () => {
                    effect.set_enabled(true);
                    this._restoreFilter = null;
                };
            }
            const screenshot = new Shell.Screenshot();
            if (rect)
                await screenshot.screenshot_area(...rect, stream);
            else
                await screenshot.screenshot(false, stream);
        } finally {
            this._restoreFilter?.();
            this._capturing = false;
            stream.close(null);
        }
        return stream.steal_as_bytes();
    }

    _select() {
        const selection = new Promise(resolve => {
            this._resolveSelection = resolve;
        });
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
                this._closeSelection();
            } else if (type === Clutter.EventType.BUTTON_PRESS) {
                if (event.get_button() === 3)
                    this._closeSelection();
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
                    this._closeSelection(rect);
                else
                    this._closeSelection();
            }
            return Clutter.EVENT_STOP;
        });
        this._grab = Main.pushModal(actor, {actionMode: Shell.ActionMode.SYSTEM_MODAL});
        if (!this._grab)
            throw new Error('Could not grab input for area selection');
        actor.grab_key_focus();
        actor.set_cursor_type(Clutter.CursorType.CROSSHAIR);
        return selection;
    }

    async _captureOverview(clipboard, save) {
        const path = GLib.build_filenamev([GLib.get_user_runtime_dir(),
            `direct-screenshot-${GLib.uuid_string_random()}.png`]);
        try {
            const bytes = await this._captureSelection();
            if (!bytes || !this._enabled)
                return;
            this._write(path, bytes);
            const executable = GLib.build_filenamev([GLib.get_home_dir(), '.local', 'bin', 'direct-screenshot']);
            const args = [executable, '--overview-capture', path];
            if (!clipboard) args.push('--no-clipboard');
            if (!save) args.push('--no-save');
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

    // Remove the overlay first so that it is not part of the screenshot.
    _closeSelection(rect = null) {
        if (this._grab) {
            Main.popModal(this._grab);
            this._grab = null;
        }
        if (this._actor) {
            this._actor.destroy();
            this._actor = null;
        }
        this._resolveSelection?.(rect);
        this._resolveSelection = null;
    }
}
