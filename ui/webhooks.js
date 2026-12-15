import { arrived, changes, element, isShowingWebhooks, state as inbox } from '/inbox/app.js';

const $ = (id) => document.getElementById(id);

const STATUSES = { success: 'Delivered', failed: 'Failed', attempting: 'Will retry', pending: 'Waiting' };

const state = { webhooks: [], examples: {}, webhook: null, deliveries: new Set(), drawn: null };

/** Other websites can't send this header here, so only this page and your apps can change webhooks. */
async function api(path, method = 'GET', body = undefined) {
    const response = await fetch(path, {
        method,
        headers: { Authorization: 'Bearer re_postbox', 'Content-Type': 'application/json' },
        body: body && JSON.stringify(body),
    });
    const answer = await response.json();
    if (!response.ok) throw Object.assign(new Error(answer.message), { status: response.status });

    return answer;
}

let hiding;
function notify(message) {
    $('webhook-notice').textContent = message;
    $('webhook-notice').hidden = !message;
    clearTimeout(hiding);
    if (message) hiding = setTimeout(() => notify(''), 8000);
}

async function attempt(action) {
    try {
        await action();
    } catch (error) {
        notify(error instanceof TypeError ? 'Can’t reach Postbox. Start it again.' : error.message);
    }
}

/** Do what the person asked for, which makes an earlier message out of date. */
function act(action) {
    notify('');

    return attempt(action);
}

/** `#webhooks/<id>` shows a webhook and `#webhooks/<id>/edit` changes it. */
function route() {
    const [, id = null, action = null] = location.hash.slice(1).split('/');

    return { id, isEditing: action === 'edit' };
}

const path = (id) => `/webhooks/${encodeURIComponent(id)}`;

let latestList = 0;

async function refresh() {
    const turn = ++latestList;
    const webhooks = (await api('/webhooks?limit=100')).data.reverse();
    if (turn !== latestList) return;
    state.webhooks = webhooks;
    $('email-event').hidden = webhooks.length === 0;
    if (isShowingWebhooks()) await render();
}

let latestPage = 0;

async function render() {
    const turn = ++latestPage;
    const isShowing = isShowingWebhooks();
    document.body.classList.toggle('on-webhooks', isShowing);
    $('inbox').hidden = isShowing;
    $('webhooks').hidden = !isShowing;
    if (isShowing) $('webhooks-link').setAttribute('aria-current', 'page');
    else $('webhooks-link').removeAttribute('aria-current');
    if (!isShowing) {
        state.drawn = null;
        return;
    }

    const { id, isEditing } = route();
    renderList(id);

    const webhook = id && (await api(path(id)).catch((error) => (error.status === 404 ? null : Promise.reject(error))));
    const deliveries = webhook && !isEditing ? await loadDeliveries(id) : null;
    if (turn !== latestPage || !isShowingWebhooks()) return;
    if (id && !webhook) {
        location.replace('#webhooks');
        return;
    }

    state.webhook = webhook;
    $('webhooks').classList.toggle('reading', Boolean(webhook));
    $('webhook').hidden = !deliveries;
    $('webhook-edit').hidden = Boolean(deliveries);
    // Redrawing the forms would undo what's being typed...
    const isNew = state.drawn !== location.hash;
    state.drawn = location.hash;

    if (isNew) $(deliveries ? 'webhook' : 'webhook-edit').scrollTop = 0;

    if (deliveries) {
        renderWebhook(webhook);
        renderDeliveries(deliveries);
        if (isNew) chooseExample(webhook.events[0]);
    } else if (isNew) {
        renderForm(webhook);
    }
}

function renderList(current) {
    $('webhooks').classList.toggle('empty', state.webhooks.length === 0);
    $('webhook-list').replaceChildren(
        ...state.webhooks.map((webhook) => {
            const link = element('a', { href: `#webhooks/${webhook.id}`, textContent: webhook.endpoint });
            if (webhook.status === 'disabled') link.append(element('span', { className: 'off', textContent: ' (off)' }));
            if (webhook.id === current) link.setAttribute('aria-current', 'true');

            return element('li', {}, link);
        }),
    );
}

function renderForm(webhook) {
    $('webhook-edit-title').textContent = webhook ? 'Edit webhook' : 'Add a webhook';
    $('webhook-edit-back').href = webhook ? `#webhooks/${webhook.id}` : '#webhooks';
    $('webhook-edit-back').hidden = !webhook;
    $('webhook-save').textContent = webhook ? 'Save changes' : 'Add webhook';
    $('webhook-endpoint').value = webhook?.endpoint ?? '';
    for (const box of eventBoxes()) box.checked = !webhook || webhook.events.includes(box.value);
    countEvents();
}

const eventBoxes = () => [...document.querySelectorAll('#webhook-events input')];

const describeEvents = (count) =>
    count === Object.keys(state.examples).length ? 'all events' : `${count} ${count === 1 ? 'event' : 'events'}`;

function countEvents() {
    const count = eventBoxes().filter((box) => box.checked).length;
    $('webhook-events-summary').textContent = `Sends ${describeEvents(count)}. Choose which`;
}

function renderWebhook(webhook) {
    const isOn = webhook.status === 'enabled';
    const { events } = webhook;

    $('webhook-title').textContent = webhook.endpoint;
    $('webhook-summary').textContent =
        `${isOn ? 'On' : 'Off'}. Sends ${events.length <= 4 ? events.join(', ') : describeEvents(events.length)}.`;
    $('webhook-toggle').textContent = isOn ? 'Turn off' : 'Turn on';
    $('webhook-change').href = `#webhooks/${webhook.id}/edit`;
    $('webhook-secret').textContent = `RESEND_WEBHOOK_SECRET=${webhook.signing_secret}`;
}

async function loadDeliveries(id) {
    const { data } = await api(`${path(id)}/events?limit=50`);

    return Promise.all(
        data.map(async (event) => {
            if (!state.deliveries.has(event.id)) return { event };
            const [details, attempts] = await Promise.all([
                api(`${path(id)}/events/${event.id}`),
                api(`${path(id)}/events/${event.id}/attempts`),
            ]);

            return { event: details, attempts: attempts.data };
        }),
    );
}

function renderDeliveries(deliveries) {
    const focused = document.activeElement?.closest('#deliveries li')?.dataset.event;

    $('deliveries-note').textContent = deliveries.length
        ? ''
        : 'Nothing yet. Send an email from your app, or send an event above.';
    $('deliveries').replaceChildren(
        ...deliveries.map(({ event, attempts }) => {
            const details = element(
                'details',
                { open: Boolean(attempts) },
                element(
                    'summary',
                    {},
                    element('span', { textContent: event.type }),
                    element('span', { className: event.status, textContent: STATUSES[event.status] }),
                    element('time', {
                        className: 'when',
                        dateTime: event.created_at,
                        textContent: arrived(event.created_at),
                    }),
                ),
            );
            if (attempts) details.append(renderDelivery(event, attempts));
            // Setting `open` above fires this too, when nothing has changed...
            details.addEventListener('toggle', () => {
                if (details.open === state.deliveries.has(event.id)) return;
                if (details.open) state.deliveries.add(event.id);
                else state.deliveries.delete(event.id);
                attempt(render);
            });
            const item = element('li', {}, details);
            item.dataset.event = event.id;

            return item;
        }),
    );
    if (focused) $('deliveries').querySelector(`[data-event="${focused}"] summary`)?.focus();
}

function renderDelivery(event, attempts) {
    const again = element('button', { type: 'button', textContent: 'Send again' });
    again.addEventListener('click', () =>
        act(() => api(`${path(state.webhook.id)}/events/${event.id}/replay`, 'POST')),
    );
    const time = (timestamp) => new Date(timestamp).toLocaleTimeString();

    return element(
        'div',
        { className: 'details' },
        ...attempts.flatMap(({ http_status_code: code, response, sent_at: sentAt }) => [
            element('p', { textContent: `${time(sentAt)}: ${code ? `your app answered ${code}` : 'no answer'}` }),
            ...(response ? [element('pre', { textContent: response })] : []),
        ]),
        ...(event.next_attempt_at
            ? [element('p', { textContent: `Next attempt at ${time(event.next_attempt_at)}` })]
            : []),
        element('p', { textContent: 'What was sent' }),
        element('pre', { textContent: JSON.stringify(event.payload, null, 4) }),
        again,
    );
}

function chooseExample(type) {
    $('example-type').value = type;
    $('example-data').value = JSON.stringify(state.examples[type], null, 4);
}

const option = (type) => element('option', { value: type, textContent: type });

function renderExamples() {
    const types = Object.keys(state.examples);
    const groups = Object.entries(Object.groupBy(types, (type) => type.split('.')[0]));
    const title = (name) => name[0].toUpperCase() + name.slice(1);

    $('webhook-events').replaceChildren(
        ...groups.map(([name, group]) =>
            element(
                'fieldset',
                {},
                element('legend', { textContent: title(name) }),
                ...group.map((type) =>
                    element('label', {}, element('input', { type: 'checkbox', value: type, checked: true }), type),
                ),
            ),
        ),
    );
    $('example-type').replaceChildren(
        ...groups.map(([name, group]) => element('optgroup', { label: title(name) }, ...group.map(option))),
    );
    renderEmailEvents();
}

/** The events that can happen to the open email. */
function renderEmailEvents() {
    const isReceived = Boolean(inbox.open?.email.received);
    const types = Object.keys(state.examples).filter(
        (type) => type.startsWith('email.') && (type === 'email.received') === isReceived,
    );
    $('email-event-type').replaceChildren(...types.map(option));
    if (!isReceived) $('email-event-type').value = 'email.opened';
}

$('email').addEventListener('opened', renderEmailEvents);

$('webhook-events').addEventListener('change', countEvents);

$('webhook-form').addEventListener('submit', (submission) => {
    submission.preventDefault();
    act(async () => {
        const { id } = route();
        const events = eventBoxes()
            .filter((box) => box.checked)
            .map((box) => box.value);
        if (events.length === 0) throw new Error('Choose at least one event.');
        const saved = await api(id ? path(id) : '/webhooks', id ? 'PATCH' : 'POST', {
            endpoint: $('webhook-endpoint').value.trim(),
            events,
        });
        location.hash = `#webhooks/${saved.id}`;
    });
});

$('webhook-toggle').addEventListener('click', () =>
    act(() =>
        api(path(state.webhook.id), 'PATCH', {
            status: state.webhook.status === 'enabled' ? 'disabled' : 'enabled',
        }),
    ),
);

$('webhook-rotate').addEventListener('click', () =>
    act(async () => {
        if (!confirm('Replace the signing secret? The old one keeps working for 24 hours.')) return;
        await api(`${path(state.webhook.id)}/signing-secret/rotate`, 'POST');
    }),
);

$('webhook-delete').addEventListener('click', () =>
    act(async () => {
        if (!confirm('Delete this webhook and its deliveries?')) return;
        const { id } = state.webhook;
        await api(path(id), 'DELETE');
        state.webhooks = state.webhooks.filter((webhook) => webhook.id !== id);
        location.hash = '#webhooks';
    }),
);

$('webhook-copy').addEventListener('click', async () => {
    const text = $('webhook-secret');
    try {
        await navigator.clipboard.writeText(text.textContent);
        $('webhook-copy').textContent = 'Copied';
        setTimeout(() => ($('webhook-copy').textContent = 'Copy'), 2000);
    } catch {
        // Browsers only allow copying on localhost or HTTPS, so leave it selected instead...
        getSelection().selectAllChildren(text);
    }
});

$('example-type').addEventListener('change', () => chooseExample($('example-type').value));

$('example-form').addEventListener('submit', (submission) => {
    submission.preventDefault();
    act(async () => {
        let data;
        try {
            data = JSON.parse($('example-data').value);
        } catch (error) {
            throw new Error(`The data isn’t valid JSON: ${error.message}`);
        }
        const { id } = await api(`/inbox${path(state.webhook.id)}/events`, 'POST', {
            type: $('example-type').value,
            data,
        });
        state.deliveries.add(id);
        await render();
    });
});

$('email-event').addEventListener('submit', (submission) => {
    submission.preventDefault();
    const result = $('email-event-result');
    act(async () => {
        const type = $('email-event-type').value;
        const email = encodeURIComponent(location.hash.slice(1));
        const { webhooks } = await api(`/inbox/emails/${email}/events`, 'POST', { type });
        result.textContent = webhooks
            ? `Sent to ${webhooks} ${webhooks === 1 ? 'webhook' : 'webhooks'}`
            : `No webhook that’s on listens for ${type}`;
    });
});

window.addEventListener('hashchange', () => {
    $('email-event-result').textContent = '';
    attempt(render);
});

attempt(async () => {
    state.examples = await api('/inbox/events');
    renderExamples();
    await render();
    await refresh();
    changes.addEventListener('open', () => attempt(refresh));
    changes.addEventListener('message', () => attempt(refresh));
});
