import { element, state } from '/inbox/app.js';

const $ = (id) => document.getElementById(id);

/** Postbox accepts 60 MB of JSON, and base64 makes files a third larger. */
const MAX_FILES = 40_000_000;

/** What the form is for: an email's ID when replying, `new`, or nothing once it was sent. */
let draft = null;

/** Addresses in a list, splitting at commas outside quotes. */
const split = (list) =>
    (Array.isArray(list) ? list : [list ?? ''])
        .flatMap((text) => text.match(/(?:"(?:\\.|[^"\\])*"|[^,])+/g) ?? [])
        .map((address) => address.trim())
        .filter(Boolean);

const bare = (address) => (address.match(/<([^<>]*)>\s*$/)?.[1] ?? address).trim().toLowerCase();

function fill(id, title, { from = '', to = '', cc = '', subject = '', quote = '' }) {
    // Closing the form keeps what was written, until it's opened for something else...
    if (draft !== id) {
        $('compose-form').reset();
        $('compose-from').value = from;
        $('compose-to').value = to;
        $('compose-cc').value = cc;
        $('compose-subject').value = subject;
        $('compose-quote').textContent = quote;
        $('compose-original').hidden = !quote;
        $('compose-original').open = false;
        draft = id;
    }
    $('compose-title').textContent = title;
    $('compose-error').hidden = true;
    $('compose-result').hidden = true;
    $('compose').showModal();
    if (from && to) $('compose-text').focus();
}

function write() {
    const last = JSON.parse(localStorage.getItem('postbox-last') ?? '{}');
    fill('new', 'Write to your app', last);
}

/** Who a reply goes from and to, as a mail app would choose. */
function participants() {
    const { email, api, conversation } = state.open;
    const [from, to, cc] = email.received
        ? [api.headers.from, split(api.headers.to), split(api.headers.cc)]
        : [api.from, split(api.to), split(api.cc)];

    // Answering your own email writes to the same people again...
    if (email.received) return { from, to, others: cc };

    const [address = '', ...rest] = to.length ? to : cc;
    // Your app may have left out the name this person wrote with...
    const earlier = conversation.find(({ received, sender }) => received && bare(sender) === bare(address));
    const self = earlier?.sender ?? address;
    const answerTo = split(api.reply_to).length ? split(api.reply_to) : split(from);
    const known = new Set([self, ...answerTo].map(bare));

    return { from: self, to: answerTo, others: [...rest, ...cc].filter((address) => !known.has(bare(address))) };
}

function reply(isToAll) {
    const { email } = state.open;
    const { from, to, others } = participants();

    fill(`${email.id}${isToAll ? ' all' : ''}`, isToAll ? 'Reply all' : 'Reply', {
        from,
        to: to.join(', '),
        cc: isToAll ? others.join(', ') : '',
        subject: /^re:/i.test(email.subject) ? email.subject : `Re: ${email.subject}`,
        quote: email.text ?? new DOMParser().parseFromString(email.html ?? '', 'text/html').body.textContent.trim(),
    });
}

async function encoded(file) {
    const url = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.addEventListener('load', () => resolve(reader.result));
        reader.addEventListener('error', () => reject(new Error(`Can’t read ${file.name}. Choose it again.`)));
        reader.readAsDataURL(file);
    });

    return { filename: file.name, content_type: file.type, content: url.slice(url.indexOf(',') + 1) };
}

async function send() {
    const files = [...$('compose-files').files];
    if (files.reduce((total, file) => total + file.size, 0) > MAX_FILES) {
        throw new Error('The attachments are over 40 MB. Choose smaller files.');
    }
    const email = {
        from: $('compose-from').value,
        to: $('compose-to').value,
        cc: $('compose-cc').value,
        subject: $('compose-subject').value,
        text: $('compose-text').value,
        in_reply_to: draft === 'new' ? null : draft.split(' ')[0],
        attachments: await Promise.all(files.map(encoded)),
    };
    const response = await fetch('/inbox/received', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(email),
    });
    const answer = await response.json();
    if (!response.ok) throw new Error(answer.message);

    if (draft === 'new') localStorage.setItem('postbox-last', JSON.stringify({ from: email.from, to: email.to }));
    draft = null;
    $('compose').close();
    location.hash = `#${answer.id}`;
    report(answer.webhooks);
}

let hiding;
function report(webhooks) {
    $('compose-result').replaceChildren(
        ...(webhooks
            ? ['Sent. Your app is being told with email.received.']
            : [
                  'Saved, but your app wasn’t told: no webhook that’s on listens for email.received. ',
                  element('a', { href: '#webhooks', textContent: 'Set up a webhook' }),
              ]),
    );
    $('compose-result').hidden = false;
    clearTimeout(hiding);
    hiding = setTimeout(() => ($('compose-result').hidden = true), 10_000);
}

$('write').addEventListener('click', write);
$('reply').addEventListener('click', () => reply(false));
$('reply-all').addEventListener('click', () => reply(true));
$('compose-cancel').addEventListener('click', () => $('compose').close());

$('email').addEventListener('opened', () => {
    $('reply-all').hidden = participants().others.length === 0;
});

$('compose-form').addEventListener('submit', async (submission) => {
    submission.preventDefault();
    $('compose-send').disabled = true;
    $('compose-error').hidden = true;
    try {
        await send();
    } catch (error) {
        $('compose-error').textContent =
            error instanceof TypeError ? 'Can’t reach Postbox. Start it, then send again.' : error.message;
        $('compose-error').hidden = false;
    } finally {
        $('compose-send').disabled = false;
    }
});
