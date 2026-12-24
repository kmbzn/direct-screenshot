const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

const image = {get_data: () => 'image'};

function setup(capture, active = true, sequences = []) {
    const effect = {
        enabled: active,
        get_enabled() { return this.enabled; },
        set_enabled(value) { this.enabled = value; },
    };
    class Extension {
        static lookupByUUID() {
            return {filter_manager: {effect_target: {current_effect: effect}}};
        }
    }
    const stream = {close() {}, steal_as_bytes() { return image; }};
    const context = vm.createContext({
        Extension,
        GLib: {file_set_contents() {}, Variant: class { constructor(_type, values) { this.values = values; } }},
        global: {display: {get_size: () => [1920, 1080]}},
        Gio: {MemoryOutputStream: {new_resizable: () => stream}},
        Shell: {WindowTracker: {get_default: () => ({get_startup_sequences: () => sequences})},
            Screenshot: class { 
            screenshot() { return capture(effect); }
            screenshot_area(...args) { return capture(effect, args.slice(0, 4)); }
        }},
    });
    const source = readFileSync(`${__dirname}/extension.js`, 'utf8')
        .replace(/^import .*;\n/gm, '')
        .replace('export default class', 'class');
    const instance = vm.runInContext(`${source}\nnew DirectScreenshotOverview()`, context);
    return {instance, effect};
}

test('filter stays disabled until screenshot completes, then returns to its original state', async () => {
    let finish;
    const {instance, effect} = setup(effect => {
        assert.equal(effect.enabled, false);
        return new Promise(resolve => { finish = resolve; });
    });
    const pending = instance._unfilteredScreenshot();
    assert.equal(effect.enabled, false);
    await assert.rejects(instance._unfilteredScreenshot(), /already in progress/);
    finish();
    assert.equal(await pending, image);
    assert.equal(effect.enabled, true);
});

test('capture failure restores the filter and permits another capture', async () => {
    const {instance, effect} = setup(() => { throw new Error('capture failed'); });
    await assert.rejects(instance._unfilteredScreenshot(), /capture failed/);
    assert.equal(effect.enabled, true);
    assert.equal(instance._capturing, false);
});

test('an already disabled filter remains disabled', async () => {
    const {instance, effect} = setup(() => Promise.resolve(), false);
    await instance._unfilteredScreenshot();
    assert.equal(effect.enabled, false);
});

function recorder() {
    const results = [];
    return {results, invocation: {
        return_value: value => results.push(value),
        return_dbus_error: (_name, message) => results.push(message),
    }};
}

test('area capture clamps to the stage and pauses the filter', async () => {
    const areas = [];
    const {instance, effect} = setup((effect, area) => {
        assert.equal(effect.enabled, false);
        areas.push(area && [...area]);
    });
    const {results, invocation} = recorder();
    await instance.CaptureAreaAsync(['out', -10, 1000, 50, 200], invocation);
    await instance.CaptureAsync(['out'], invocation);
    await instance.CaptureAreaAsync(['out', 2000, 0, 50, 50], invocation);
    assert.deepEqual(areas, [[0, 1000, 40, 80], undefined]);
    assert.deepEqual(results.slice(0, 2), [null, null]);
    assert.match(results[2], /outside the screen/);
    assert.equal(effect.enabled, true);
});

test('selection reports capture, cancellation, overlap and failure, then allows another', async () => {
    const {instance} = setup(() => {});
    instance._enabled = true;
    const {results, invocation} = recorder();
    let finish;
    instance._select = () => new Promise(resolve => { finish = resolve; });
    const pending = instance.CaptureSelectionAsync(['out'], invocation);
    await instance.CaptureSelectionAsync(['out'], invocation);
    finish([1, 2, 30, 40]);
    await pending;
    instance._select = () => Promise.resolve(null);
    await instance.CaptureSelectionAsync(['out'], invocation);
    instance._select = () => { throw new Error('no grab'); };
    await instance.CaptureSelectionAsync(['out'], invocation);
    assert.deepEqual(results.map(r => r.values?.[0] ?? r), [false, true, false, 'Error: no grab']);
    assert.equal(instance._busy, false);
});

test('a capture request ends only the unnamed launch sequence of the shortcut', () => {
    const sequence = name => ({
        completed: false,
        get_completed() { return this.completed; },
        get_name: () => name,
        get_application_id: () => null,
        complete() { this.completed = true; },
    });
    const shortcut = sequence(null);
    const app = sequence('App');
    const {instance} = setup(() => Promise.resolve(), false, [shortcut, app]);
    instance._finishShortcutLaunch();
    assert.equal(shortcut.completed, true);
    assert.equal(app.completed, false);
});
