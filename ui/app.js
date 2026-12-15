const $ = (id) => document.getElementById(id);
const main = $('inbox');

const state = { list: null, open: null, view: 'html' };

/** Email content only ever reaches the page as text, or inside the sandboxed frame. */
export function element(tag, properties = {}, ...children) {
    const node = Object.assign(document.createElement(tag), properties);
    node.append(...children);

    return node;
}

async function request(path, options) {
    const response = await fetch(`/inbox/emails${path}`, options);
    if (!response.ok && response.status !== 404) {
        throw new Error(`Postbox answered ${response.status}. Check the terminal it runs in.`);
    }

    return response;
}

function notify(message) {
    $('notice').textContent = message;
    $('notice').hidden = !message;
}

async function attempt(action) {
    try {
        await action();
    } catch (error) {
        main.classList.remove('empty');
        notify(error instanceof TypeError ? 'Can’t reach Postbox. Start it again to see new emails.' : error.message);
    }
}

export function arrived(timestamp) {
    const date = new Date(timestamp);
    const isToday = date.toDateString() === new Date().toDateString();

    return isToday
        ? date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
        : date.toLocaleDateString([], { day: 'numeric', month: 'short' });
}

function size(bytes) {
    if (bytes < 1000) return `${bytes} bytes`;
    if (bytes < 1_000_000) return `${Math.round(bytes / 1000)} KB`;

    return `${(bytes / 1_000_000).toFixed(1)} MB`;
}

/** The webhooks have the page while the address starts with `#webhooks`. */
export const isShowingWebhooks = () => /^#webhooks(\/|$)/.test(location.hash);

const selected = () => (isShowingWebhooks() ? '' : decodeURIComponent(location.hash.slice(1)));

let latestList = 0;

async function loadList() {
    const turn = ++latestList;
    const search = $('search').value.trim();
    const list = await (await request(`?q=${encodeURIComponent(search)}`)).json();
    // A slower, older search must not replace a newer one...
    if (turn !== latestList) return;

    state.list = list;
    renderList(search);
}

function renderList(search) {
    const { total, unread, emails } = state.list;
    const isEmpty = total === 0 && !search;

    document.title = unread ? `(${unread}) Postbox` : 'Postbox';
    main.classList.toggle('empty', isEmpty);
    $('setup').hidden = !isEmpty;
    $('clear').hidden = isEmpty;

    if (total === 0 && search) notify('No emails match your search.');
    else if (total > emails.length) notify(`Showing the newest ${emails.length} of ${total}. Search to find older ones.`);
    else notify('');

    const focused = document.activeElement?.closest('#emails a')?.hash;
    $('emails').replaceChildren(
        ...emails.map((email) => {
            const link = element(
                'a',
                { href: `#${email.id}`, className: email.read ? '' : 'unread' },
                element('span', { className: 'to', textContent: `To ${email.recipients}` }),
                element('time', { dateTime: email.created_at, textContent: arrived(email.created_at) }),
                element('span', { className: 'title', textContent: email.subject || 'No subject' }),
                element('span', { className: 'preview', textContent: email.preview }),
            );
            if (email.id === selected()) link.setAttribute('aria-current', 'true');

            return element('li', {}, link);
        }),
    );
    if (focused) [...document.querySelectorAll('#emails a')].find((link) => link.hash === focused)?.focus();

    $('unselected').hidden = isEmpty || Boolean(selected());
}

async function loadEmail() {
    const id = selected();

    for (const link of document.querySelectorAll('#emails a')) {
        if (link.hash === `#${id}`) link.setAttribute('aria-current', 'true');
        else link.removeAttribute('aria-current');
    }
    if (!id) return closeEmail();
    if (state.open?.email.id === id) return;

    const response = await request(`/${encodeURIComponent(id)}`);
    if (selected() !== id) return;
    if (response.status === 404) {
        history.replaceState(null, '', location.pathname);
        return closeEmail();
    }

    state.open = await response.json();
    if (selected() === id) renderEmail();
}

function closeEmail() {
    state.open = null;
    $('email').hidden = true;
    $('body').replaceChildren();
    $('unselected').hidden = main.classList.contains('empty');
    main.classList.remove('reading');
}

function renderEmail() {
    const { email, request } = state.open;
    const list = (value) => (Array.isArray(value) ? value.join(', ') : value);
    const when = new Date(email.created_at);

    $('subject').textContent = email.subject || 'No subject';
    $('addresses').replaceChildren(
        ...[
            ['From', request.from],
            ['To', list(request.to)],
            ['Cc', list(request.cc)],
            ['Bcc', list(request.bcc)],
            ['Reply to', list(request.reply_to)],
            ['Scheduled for', request.scheduled_at],
            ['Template', request.template?.id],
            ['Topic', request.topic_id],
            ['Tags', request.tags?.map((tag) => `${tag.name}: ${tag.value}`).join(', ')],
        ]
            .filter(([, value]) => value)
            .flatMap(([name, value]) => [
                element('dt', { textContent: name }),
                element('dd', { textContent: value }),
            ]),
    );

    $('postmark-title').textContent = `Received ${when.toLocaleString()}`;
    $('postmark-day').textContent = when.toLocaleDateString([], { day: 'numeric', month: 'short' });
    $('postmark-time').textContent = when.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false });
    $('postmark-year').textContent = when.getFullYear();

    $('attachments').replaceChildren(
        ...email.attachments.map((file) =>
            file.url
                ? element('li', {}, `${file.filename} (linked from ${file.url})`)
                : element(
                      'li',
                      {},
                      element('a', {
                          href: `/inbox/emails/${email.id}/attachments/${file.id}`,
                          textContent: file.filename,
                      }),
                      ` ${size(file.size)}`,
                  ),
        ),
    );

    $('email').hidden = false;
    $('unselected').hidden = true;
    main.classList.add('reading');
    renderBody();
}

function renderBody() {
    const { email, request } = state.open;
    const isAvailable = { html: email.html, text: email.text, source: email.html, request: true };
    const view = isAvailable[state.view] ? state.view : ['html', 'text', 'request'].find((name) => isAvailable[name]);

    for (const button of $('views').children) {
        button.disabled = !isAvailable[button.dataset.view];
        button.setAttribute('aria-pressed', String(button.dataset.view === view));
    }
    $('narrow-label').hidden = view !== 'html';
    $('body').className = view === 'html' && $('narrow').checked ? 'narrow' : '';

    if (view === 'html') {
        const frame = element('iframe', { title: 'Email', src: `/inbox/emails/${email.id}/html` });
        frame.setAttribute('sandbox', 'allow-popups allow-popups-to-escape-sandbox');
        $('body').replaceChildren(frame);
    } else {
        const content = { text: email.text, source: email.html, request: JSON.stringify(request, null, 4) };
        $('body').replaceChildren(element('pre', { textContent: content[view] }));
    }
}

$('setup-env').textContent = `MAIL_MAILER=resend\nRESEND_BASE_URL=${location.origin}\nRESEND_API_KEY=re_local`;
$('setup-rust').textContent = [
    'if let Some(url) = env.get::<String>("RESEND_BASE_URL") {',
    '    mail.add_mailer("resend", Resend::from_env(env).endpoint(url));',
    '}',
].join('\n');
$('setup-curl').textContent = [
    `curl ${location.origin}/emails \\`,
    `  -H 'Authorization: Bearer re_local' \\`,
    `  --json '{"from":"App <app@example.com>","to":"you@example.com","subject":"Hello","html":"<p>It works</p>"}'`,
].join('\n');

$('views').addEventListener('click', ({ target }) => {
    const view = target.closest('button')?.dataset.view;
    if (!view) return;
    state.view = view;
    renderBody();
});

$('narrow').addEventListener('change', () => {
    $('body').classList.toggle('narrow', $('narrow').checked);
});

$('delete').addEventListener('click', () =>
    attempt(async () => {
        const { id } = state.open.email;
        const emails = state.list.emails;
        const index = emails.findIndex((email) => email.id === id);
        const next = emails[index + 1] ?? emails[index - 1];

        await request(`/${id}`, { method: 'DELETE' });
        if (next && index !== -1) location.replace(`#${next.id}`);
        else location.hash = '';
    }),
);

$('clear').addEventListener('click', () =>
    attempt(async () => {
        if (!confirm('Delete every email in Postbox, including any your search is hiding?')) return;
        $('search').value = '';
        await request('', { method: 'DELETE' });
        location.hash = '';
    }),
);

let typing;
$('search').addEventListener('input', () => {
    clearTimeout(typing);
    typing = setTimeout(() => attempt(loadList), 120);
});

window.addEventListener('hashchange', () => attempt(loadEmail));

// `open` also fires after the server comes back, to catch up on what was missed...
export const changes = new EventSource('/inbox/changes');
changes.addEventListener('open', () => attempt(loadList));
changes.addEventListener('message', () => attempt(loadList));
changes.addEventListener('error', () => attempt(loadList));

attempt(loadEmail);
