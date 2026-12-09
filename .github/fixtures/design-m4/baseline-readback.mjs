import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import {setTimeout as pause} from 'node:timers/promises';
import {pathToFileURL} from 'node:url';

const [phase, resultDirectory, host] = process.argv.slice(2);
assert(['seed', 'reopen'].includes(phase));
assert.match(host, /^http:\/\/127\.0\.0\.1:[0-9]+\/$/);
const root = pathToFileURL(path.resolve(resultDirectory) + path.sep);
const baselinePath = '/api/design/visual-baseline';

const {project, artifact, staticProject, staticArtifact} = JSON.parse(fs.readFileSync(new URL('fixture-ids.json', root)));
const statePath = '/api/design/artifacts/'+artifact+'/visual-baseline';
const files = new URL('http-fixture/design/projects/' + project + '/artifacts/' + artifact + '/', root);
const manifest = new URL('quality/manifest.json', files);
const scenarios = new URL('scenarios.json', files);
const read = path => JSON.parse(fs.readFileSync(path));
const digest = path => crypto.createHash('sha256').update(fs.readFileSync(path)).digest('hex');
const write = (name, value) => fs.writeFileSync(new URL(name, root), JSON.stringify(value, null, 2)+'\n');
const port = fs.readFileSync(new URL(phase+'-ui-profile/DevToolsActivePort', root), 'utf8').split('\n')[0];
assert.match(port.trim(), /^[0-9]+$/);
const dev = 'http://127.0.0.1:' + port.trim();
const opened = new Set();
const requests = [];
const timeline = [];
const saveStep = (step, evidence = {}) => {
  const entry = {step, at: new Date().toISOString(), ...evidence};
  timeline.push(entry);
  write(phase+'-timeline.json', timeline);
  console.log(step);
};

async function eventually(predicate, label, timeout = 25_000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const value = await predicate();
    if (value) return value;
    await pause(120);
  }
  throw new Error('Timed out waiting for ' + label);
}

async function connect(id, url, label) {
  const ws = new WebSocket(url);
  opened.add(ws);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve, {once:true});
    ws.addEventListener('error', reject, {once:true});
  });
  const interrupted = [];
  let counter = 0;
  const pending = new Map();
  ws.addEventListener('message', ({data}) => {
    const message = JSON.parse(data);
    if (message.method === 'Network.responseReceived') {
      const response = message.params.response;
      const location = new URL(response.url);
      if (location.origin === new URL(host).origin && (location.pathname.startsWith('/api/design/artifacts/'+artifact+'/') || location.pathname==='/api/design/visual-baseline')) {
        requests.push({tab:label, path:location.pathname, status:response.status, cacheControl:Object.entries(response.headers).find(([key])=>key.toLowerCase()==='cache-control')?.[1], responseId:message.params.requestId});
      }
    }
    if (message.method === 'Fetch.requestPaused') {
      const {requestId, responseStatusCode, request} = message.params;
      const intercept = {requestId, responseStatusCode, url:request.url, method:request.method};
      interrupted.push(intercept);
      void command('Fetch.getResponseBody', {requestId})
        .then(result => {
          const body = result.base64Encoded ? Buffer.from(result.body,'base64').toString('utf8') : result.body;
          const data = JSON.parse(body);
          intercept.serverRevision = data.revisionId;
          intercept.operationId = data.operationId ?? data.revisions.at(-1)?.operationId;
          intercept.captured = true;
        })
        .catch(error => {
          intercept.error = String(error);
          void command('Fetch.failRequest',{requestId,errorReason:'Failed'});
        });
    }
    const call = pending.get(message.id);
    if (!call) return;
    pending.delete(message.id);
    if (message.error) call.reject(new Error(message.error.message));
    else call.resolve(message.result);
  });
  const command = (method, params = {}) => new Promise((resolve,reject) => {
    const request = ++counter;
    pending.set(request,{resolve,reject});
    ws.send(JSON.stringify({id:request,method,params}));
    setTimeout(() => { if (pending.delete(request)) reject(new Error(method+' timeout')); }, 12_000).unref();
  });
  const evaluate = async expression => {
    const reply = await command('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});
    if (reply.exceptionDetails) throw new Error(reply.exceptionDetails.exception?.description ?? reply.exceptionDetails.text);
    return reply.result.value;
  };
  const select = (text, match) => `[...document.querySelectorAll('button,[role="button"],textarea')].filter(e=> {
    const key = ${JSON.stringify(text)};
    return e.getBoundingClientRect().width && e.getBoundingClientRect().height && (
      ${match === 'comparison' ? "e.innerText?.startsWith(key.split('|')[0]) && e.innerText?.replace(/\\s/g,'').includes(key.split('|')[1])" : match === 'suffix' ? "e.innerText?.trim().endsWith(key)" : match === 'prefix' ? "e.innerText?.startsWith(key)" : "[e.innerText?.trim(),e.getAttribute('aria-label'),e.title].includes(key)"}
    );
  })`;
  const click = async (text, match, index, touch = false) => {
    await fetch(dev+'/json/activate/'+id);
    const target = await eventually(() => evaluate(`(() => {
      const list=${select(text,match)};
      const e=Number.isInteger(${JSON.stringify(index ?? null)}) ? list[${JSON.stringify(index ?? null)}] : list.at(-1);
      if(!e || e.disabled) return null;
      e.scrollIntoView({block:'center'});
      const r=e.getBoundingClientRect(), x=r.x+r.width/2, y=r.y+r.height/2;
      if (!e.contains(document.elementFromPoint(x,y))) return null;
      return {x,y};
    })()`), 'click target '+text);
    if (touch) {
      await command('Input.dispatchTouchEvent', {type: 'touchStart', touchPoints: [target]});
      await command('Input.dispatchTouchEvent', {type: 'touchEnd', touchPoints: []});
      return;
    }
    await command('Input.dispatchMouseEvent',{type:'mousePressed',button:'left',clickCount:1,...target});
    await command('Input.dispatchMouseEvent',{type:'mouseReleased',button:'left',clickCount:1,...target});
  };
  await command('Network.enable');
  return {
    command, evaluate, click, interrupted,
    tap(text, match) {
      return click(text, match, undefined, true);
    },
    async key(key, code) {
      const event = {key, code:key, windowsVirtualKeyCode:code};
      await command('Input.dispatchKeyEvent',key === 'Enter'
        ? {type:'keyDown', text:'\r', unmodifiedText:'\r', ...event}
        : {type:'rawKeyDown', ...event});
      await command('Input.dispatchKeyEvent',{type:'keyUp', ...event});
    },
    bodyHas(text) { return evaluate(`document.body.innerText.includes(${JSON.stringify(text)})`); },
    dialog() { return evaluate("document.querySelector('[role=dialog]')?.innerText ?? ''"); },
  };
}

async function tab(label, projectTitle = 'TSX visual review fixture', artifactTitle = 'Compiled cart state') {
  const response = await fetch(dev+'/json/new?'+encodeURIComponent(host),{method:'PUT'});
  assert(response.ok);
  const page = await response.json();
  const view = await connect(page.id,page.webSocketDebuggerUrl,label);
  await view.click('设计空间');
  try {
    await eventually(() => view.evaluate(`(() => {
      const key = ${JSON.stringify(projectTitle)};
      const button = [...document.querySelectorAll('button[aria-label]')].find(e => e.getAttribute('aria-label') === key);
      if (!button || button.disabled) return false;
      button.focus();
      return document.activeElement === button;
    })()`), 'project button '+projectTitle);
    await view.key('Enter',13);
    await view.click(artifactTitle);
  } catch (error) {
    write(phase+'-'+label+'-debug.json', await view.evaluate(`({
      text:document.body.innerText.slice(-6000),
      controls:[...document.querySelectorAll('button,[role=button]')].map(e => ({text:e.innerText, aria:e.getAttribute('aria-label'), title:e.title})).slice(-60),
    })`));
    throw error;
  }
  return view;
}

async function edit(view, change) {
  await view.click('预览场景清单');
  const draft = await eventually(() => view.evaluate("document.querySelector('[role=dialog] textarea')?.value"),'scenario editor');
  const value = JSON.parse(draft);
  change(value);
  await view.evaluate("document.querySelector('[role=dialog] textarea').select()");
  await view.command('Input.insertText',{text:JSON.stringify(value,null,2)});
  await view.click('保存');
  await eventually(async () => (await view.dialog()) === '' && (await view.bodyHas(value.scenarios[0].title)), 'saved scenario editor');
  assert.deepEqual(read(scenarios),value);
}

const sizes = [[1440, 900], [768, 1024], [390, 844]];
const manifestBytes = () => digest(manifest);

function captures(disk, review) {
  const groups = ['empty', 'error'].map(scenarioId =>
    review.run.diffs.filter(item => item.scenarioId === scenarioId));
  for (const group of groups) {
    assert.deepEqual(group.map(item => [item.viewport.width, item.viewport.height]), sizes);
  }
  const entries = Object.values(review.entries);
  assert.equal(entries.length, 6);
  const images = new URL('quality/screenshots/', files);
  const imageBytes = new Map(fs.readdirSync(images).map(name => [name.split('.')[0], new URL(name, images)]));
  const hashes = entries.map(item => {
    const real = imageBytes.get(item.imageHash);
    assert(real, 'missing content-addressed image');
    const bytes = fs.readFileSync(real);
    assert.equal(bytes.subarray(0,8).toString('hex'), '89504e470d0a1a0a');
    assert.deepEqual([bytes.readUInt32BE(16),bytes.readUInt32BE(20)], [item.viewport.width,item.viewport.height]);
    return item.imageHash;
  });
  assert.equal(new Set(hashes).size, 6, 'the states must differ visually');
  return {groups, hashes: hashes.sort(), revision: disk.revisionId};
}

async function currentReview(view, previous) {
  return eventually(async () => {
    const dialog = await view.dialog();
    if (!fs.existsSync(manifest)) return false;
    const run = read(manifest).reviews.find(item => item.run.reviewId !== previous && dialog.includes(item.run.reviewId));
    return run || false;
  }, 'visual review with saved screenshots');
}

const reviewLabel = '质量审查（可访问性/内容）';
const acceptLabel = '接受为基线';
const acceptedImages = items => Object.values(items).map(item => item.imageHash).sort();

async function run(view, label, previous) {
  await view.click(label);
  return currentReview(view, previous);
}

async function accept(view, review) {
  const images = captures(read(manifest), review);
  await view.click(acceptLabel);
  await eventually(() => read(manifest).revisionId !== images.revision, 'new baseline revision');
  await eventually(() => view.bodyHas('已接受当前画面为视觉基线'), 'accepted baseline notice');
  const after = read(manifest);
  assert.deepEqual(acceptedImages(after.baselines), images.hashes);
  return {id:after.revisionId, hashes:images.hashes};
}

async function verifyRejectedWrite(view) {
  const quality = new URL('quality/', files);
  const originalMode = fs.statSync(quality).mode & 0o777;
  const before = manifestBytes();
  const start = requests.length;
  let body;
  fs.chmodSync(quality, originalMode & ~0o222);
  try {
    await view.click(acceptLabel);
    const failed = await eventually(() => requests.slice(start).find(
      row => row.tab === 'first' && row.path === baselinePath && row.status === 500
    ), 'failed manifest publication from the server');
    const response = await view.command('Network.getResponseBody',{requestId:failed.responseId});
    body = JSON.parse(response.base64Encoded ? Buffer.from(response.body,'base64').toString('utf8') : response.body);
    assert.equal(body.code,'design_baseline_not_published');
    await eventually(() => view.bodyHas('接受视觉基线失败'), 'confirmed failure message');
    assert.equal(manifestBytes(),before);
    assert(!requests.slice(start).some(row => row.tab === 'first' && row.path === statePath));
  } finally {
    fs.chmodSync(quality,originalMode);
  }
  return {status:500,code:body.code,manifestSha256:before,noReadback:true};
}

async function checkComparisons(view, current, baseline, mode = 'mouse') {
  const byKeyboard = mode === 'keyboard';
  const checked = [];
  const expected = captures(read(manifest), current).groups.flat();
  let focused = await view.evaluate('document.activeElement?.innerText');
  for (const row of expected) {
    const title = row.scenarioId === 'empty' ? 'Empty cart' : 'Error cart';
    const sizeLabel = row.viewport.width + '×' + row.viewport.height;
    if (byKeyboard) {
      const targetFocused = () => focused?.startsWith(title) && focused.includes(sizeLabel);
      if (!checked.length) {
        for (let tabs = 0; tabs < 12 && !targetFocused(); tabs++) {
          await view.key('Tab',9);
          focused = await view.evaluate('document.activeElement?.innerText');
        }
      }
      assert(targetFocused(), 'unexpected comparison focus: ' + focused);
      await view.key('Enter',13);
      await eventually(async () => (await view.evaluate(
        "document.activeElement?.getAttribute('aria-pressed')"
      )) === 'true', 'selected comparison '+title+' '+sizeLabel);
    } else if (mode === 'touch') {
      await view.tap(title + '|' + sizeLabel, 'comparison');
    } else {
      await view.click(title+'|'+sizeLabel, 'comparison');
    }
    const decoded = await eventually(() => view.evaluate(`(() => {
      const images = [...document.querySelectorAll('[role=dialog] img')];
      if (images.length !== 2 || images.some(img => !img.complete)) return null;
      return images.map(img => ({
        width: img.naturalWidth,
        height: img.naturalHeight,
        src: img.currentSrc,
        label: img.closest('figure')?.querySelector('figcaption')?.innerText,
      }));
    })()`), 'decoded comparison '+sizeLabel);
    const expectedHashes = [row.currentHash, row.baselineHash];
    assert(baseline.hashes.includes(expectedHashes[1]));
    const actual = decoded.map(img => {
      assert.deepEqual([img.width,img.height],[row.viewport.width,row.viewport.height]);
      assert(img.src.startsWith('data:image/png;base64,'));
      return crypto.createHash('sha256').update(Buffer.from(img.src.split(',')[1],'base64')).digest('hex');
    });
    const path = hash => new URL('quality/screenshots/'+hash+'.png',files);
    assert.deepEqual(decoded.map(img => img.label), ['本轮截图', '审查时基线']);
    assert.deepEqual(actual, expectedHashes.map(hash => digest(path(hash))));
    checked.push({scenario:row.scenarioId,viewport:row.viewport,images:expectedHashes});
    if (byKeyboard && checked.length < expected.length) {
      await view.key('Tab',9);
      focused = await view.evaluate('document.activeElement?.innerText');
    }
  }
  return checked;
}

function baselineRecord(disk) {
  const revision = disk.revisions.find(item => item.id === disk.revisionId);
  return {id:revision.id,parentId:revision.parentId,operationId:revision.operationId,
    restoredFrom:revision.restoredFrom,hashes:acceptedImages(disk.baselines)};
}

try {
  if (phase === 'seed') {
    const firstTab = await tab('first');
    await edit(firstTab, value => {
      value.scenarios = ['empty','error'].map(status => ({
        id:status, title:status === 'empty' ? 'Empty cart' : 'Error cart', route:'/',
        state:{status}, viewportIds:[], ready:{selector:'#status',text:status},
      }));
    });
    const first = await run(firstTab,reviewLabel);
    assert(first.run.diffs.every(item => item.changedRatio == null));
    assert.equal((await firstTab.dialog()).match(/无基线/g)?.length, 6);
    assert(!(await firstTab.dialog()).includes('差异超出阈值'));
    const rejectedWrite = process.platform === 'win32' ? null : await verifyRejectedWrite(firstTab);
    await accept(firstTab,first);
    const original = baselineRecord(read(manifest));
    await eventually(async () => !(await firstTab.bodyHas('已接受当前画面为视觉基线')), 'first toast expires');
    const response = await fetch(host+'api/design/artifacts/'+artifact+'/restore', {
      method:'POST', headers:{'Content-Type':'application/json'},body:JSON.stringify({versionId:2}),
    });
    assert(response.ok, await response.clone().text());
    assert.equal((await response.json()).currentVersion,2);
    const changed = await run(firstTab,'重新审查',first.run.reviewId);
    assert.equal(changed.run.baselineRevision,original.id);
    assert(changed.run.diffs.every(item=>item.changedRatio>0));
    const changedHtml = await firstTab.dialog();
    assert.equal(changedHtml.match(/差异超出阈值/g)?.length, changed.run.diffs.filter(item => !item.passed).length);
    assert(changedHtml.includes('差异超出阈值'));
    assert(!changedHtml.includes('无基线'));
    saveStep('The review labels six missing baselines and identifies changed viewports after comparison', {missing:6, aboveThreshold:changed.run.diffs.filter(item => !item.passed).length});
    const expected = captures(read(manifest), changed).hashes;
    assert(!expected.some(hash => original.hashes.includes(hash)));

    const viewportState = `() => ({
      href: location.href,
      screen: {width: innerWidth, height: innerHeight, scale: visualViewport?.scale},
      ready: document.readyState,
      title: document.title,
      dialogs: [...document.querySelectorAll('[role=dialog]')].map(d => d.innerText.slice(0, 160)),
      page: document.body?.innerText.slice(-900),
    })`;
    const beforeDimensions = await firstTab.evaluate(`(${viewportState})()`);
    await firstTab.command('Emulation.setDeviceMetricsOverride', {
      width: 390, height: 844, deviceScaleFactor: 2, mobile: true,
    });
    const afterDimensions = await firstTab.evaluate(`(${viewportState})()`);
    await firstTab.command('Emulation.setTouchEmulationEnabled', {enabled: true, maxTouchPoints: 1});
    const afterTouch = await firstTab.evaluate(`(${viewportState})()`);
    write('narrow-viewport-diagnostic.json', {beforeDimensions, afterDimensions, afterTouch});
    const layout = await eventually(() => firstTab.evaluate(`(() => {
      const dialog = document.querySelector('[role=dialog]');
      const viewport = window.visualViewport;
      if (!dialog || window.innerWidth !== 390 || window.innerHeight !== 844) return null;
      const box = dialog.getBoundingClientRect();
      return {
        width: viewport.width,
        height: viewport.height,
        dpr: devicePixelRatio,
        touchPoints: navigator.maxTouchPoints,
        dialogLeft: box.left,
        dialogRight: box.right,
        dialogScrollWidth: dialog.scrollWidth,
        dialogClientWidth: dialog.clientWidth,
      };
    })()`), '390 by 844 touch viewport');
    assert.equal(layout.dpr, 2);
    assert.equal(layout.touchPoints, 1);
    assert(layout.dialogLeft >= -1 && layout.dialogRight <= layout.width + 1, JSON.stringify(layout));
    assert(layout.dialogScrollWidth <= layout.dialogClientWidth + 1, JSON.stringify(layout));
    const narrowPairs = await checkComparisons(firstTab, changed, original, 'touch');
    assert.equal(narrowPairs.length, 6);
    assert(narrowPairs.every(pair => pair.images[0] !== pair.images[1]));
    await firstTab.command('DOM.enable');
    await firstTab.command('CSS.enable');
    const {root: documentNode} = await firstTab.command('DOM.getDocument');
    const {nodeIds: chineseLabels} = await firstTab.command('DOM.querySelectorAll', {
      nodeId: documentNode.nodeId,
      selector: '[role=dialog] h2, [role=dialog] figcaption',
    });
    assert.equal(chineseLabels.length, 3);
    const labelFonts = [];
    for (const nodeId of chineseLabels) {
      const [{outerHTML}, {fonts}] = await Promise.all([
        firstTab.command('DOM.getOuterHTML', {nodeId}),
        firstTab.command('CSS.getPlatformFontsForNode', {nodeId}),
      ]);
      assert(fonts.some(font => /Noto.*CJK|Microsoft YaHei|Microsoft JhengHei|SimSun|SimHei|DengXian|MingLiU|Yu Gothic|Meiryo|MS P?Gothic|Malgun Gothic/i.test(font.familyName) && font.glyphCount > 0),
        JSON.stringify({outerHTML, fonts}));
      labelFonts.push({outerHTML, fonts});
    }
    write('narrow-label-fonts.json', labelFonts);
    const narrowShot = await firstTab.command('Page.captureScreenshot', {format: 'png'});
    fs.writeFileSync(new URL('narrow-viewport-review.png', root), Buffer.from(narrowShot.data, 'base64'));

    await firstTab.command('Fetch.enable',{patterns:[{
      urlPattern:new URL(baselinePath,host).href,requestStage:'Response',
    }]});
    await firstTab.tap(acceptLabel);
    const held = await eventually(() => firstTab.interrupted.find(item=>item.captured),'held successful acceptance response');
    const later = baselineRecord(read(manifest));
    assert.equal(held.responseStatusCode,200);
    assert.equal(held.method,'POST');
    assert.equal(held.serverRevision,later.id);
    assert.equal(held.operationId,later.operationId);
    assert.equal(later.parentId,original.id);
    assert.deepEqual(later.hashes,expected);
    assert.match(later.operationId,/^[a-f0-9]{32}$/);
    const heldBaselineDigest = manifestBytes();
    write('narrow-viewport-evidence.json', {
      verifiedAt: new Date().toISOString(),
      ...layout,
      review: changed.run.reviewId,
      reviewBaseline: original.id,
      pairs: narrowPairs,
      acceptedRevision: later.id,
      acceptedHashes: later.hashes,
      baselineRequestStatus: held.responseStatusCode,
      screenshotSha256: digest(new URL('narrow-viewport-review.png', root)),
    });
    saveStep('390 × 844 touch UI displayed all six current/baseline pairs in order and accepted the reviewed PNGs',
      {review: changed.run.reviewId, pairs: narrowPairs.length, acceptedRevision: later.id});
    await firstTab.command('Emulation.setTouchEmulationEnabled', {enabled: false});
    await firstTab.command('Emulation.clearDeviceMetricsOverride');
    saveStep('First tab committed six reviewed images and its response was held',
      {baseline:later.id,manifestSha256:heldBaselineDigest});

    const secondTab = await tab('second');
    const secondReview = await run(secondTab,reviewLabel);
    assert.equal(secondReview.run.baselineRevision,later.id);
    assert(secondReview.run.diffs.every(item=>item.changedRatio===0));
    await secondTab.click('恢复基线','prefix');
    await eventually(() => secondTab.bodyHas('已恢复所选基线'),'second tab restores original baseline');
    const restored = baselineRecord(read(manifest));
    const restoredDigest = manifestBytes();
    assert.equal(restored.parentId,later.id);
    assert.equal(restored.restoredFrom,original.id);
    assert.notEqual(restored.operationId,later.operationId);
    assert.deepEqual(restored.hashes,original.hashes);
    saveStep('Second tab restored a distinct revision while the first response was held',
      {baseline:restored.id,manifestSha256:restoredDigest});

    const start = requests.length;
    await firstTab.command('Fetch.failRequest',{requestId:held.requestId,errorReason:'Aborted'});
    const check = await eventually(() => requests.slice(start).find(row=>row.tab==='first' && row.path===statePath),
      'first tab reads active revision after lost response');
    const raw = await firstTab.command('Network.getResponseBody',{requestId:check.responseId});
    const state = JSON.parse(raw.base64Encoded ? Buffer.from(raw.body,'base64').toString('utf8') : raw.body);
    assert.equal(state.artifactId,artifact);
    assert.equal(state.revisionId,restored.id);
    assert.equal(state.operationId,restored.operationId);
    assert.equal(check.cacheControl,'no-store');
    await eventually(() => firstTab.bodyHas('基线已在其他窗口或会话中更新'),'first tab shows a stale baseline');
    assert(!await firstTab.bodyHas('已接受当前画面为视觉基线'));
    assert(!await firstTab.bodyHas('接受视觉基线失败'));
    assert(await firstTab.evaluate(`[...document.querySelectorAll('[role=dialog] button')].find(b=>b.innerText==='接受为基线').disabled`));
    const priorPairs = await checkComparisons(firstTab,changed,original);
    assert.equal(priorPairs.length,6);
    assert.equal(manifestBytes(),restoredDigest);
    assert.equal(requests.slice(start).filter(row=>row.tab==='first' && row.path===baselinePath).length,0);
    assert.equal(firstTab.interrupted.length,1);
    const screenshot = await firstTab.command('Page.captureScreenshot',{format:'png'});
    fs.writeFileSync(new URL('superseded-baseline-review.png',root),Buffer.from(screenshot.data,'base64'));
    await firstTab.command('Fetch.disable');
    saveStep('First tab retained its reviewed images and stopped writes after readback of the other operation',
      {readback:state.revisionId,priorPairCount:priorPairs.length,manifestSha256:manifestBytes()});

    const rereview = await run(firstTab,'重新审查',changed.run.reviewId);
    assert.equal(rereview.run.baselineRevision,restored.id);
    assert(rereview.run.diffs.every(item=>item.changedRatio>0));
    await accept(firstTab,rereview);
    const reaccepted = baselineRecord(read(manifest));
    assert.equal(reaccepted.parentId,restored.id);
    assert.deepEqual(reaccepted.hashes,expected);
    write('seed.json',{manifestSha256:manifestBytes(),original,later,restored,reaccepted,held,
      rejectedWrite:rejectedWrite ? {...rejectedWrite,retrySucceeded:true} : null,
      holdReadback:{heldBaselineDigest,restoredDigest,state,priorPairs,noRepeatedPost:true},timeline});
  } else {
    const seed = read(new URL('seed.json',root));
    assert.equal(manifestBytes(),seed.manifestSha256);
    const view = await tab('reopen');
    const review = await run(view,reviewLabel);
    assert.equal(review.run.baselineRevision,seed.reaccepted.id);
    assert(review.run.diffs.every(item=>item.changedRatio===0));
    const pairs = await checkComparisons(view, review, seed.reaccepted, 'keyboard');
    assert.equal(pairs.length,6);
    assert(pairs.every(row => row.images[0]===row.images[1]));
    await view.key('Escape',27);
    await eventually(async () => (await view.dialog()) === '', 'Escape dismisses the review');
    const reopenedFocus = await eventually(
      () => view.evaluate(`document.activeElement?.getAttribute('aria-label') === ${JSON.stringify(reviewLabel)}
        ? document.activeElement.getAttribute('aria-label') : null`),
      'focus returns to Quality Review after Escape'
    );
    saveStep('New server and Chrome profile replayed the six explicitly reaccepted images',
      {revision:seed.reaccepted.id,pairCount:pairs.length,keyboardSelection:true,escapeDismissed:true,returnedFocus:reopenedFocus});
    const staticView = await tab('static', 'Deterministic findings fixture', 'Static check page');
    const staticManifest = new URL('http-fixture/design/projects/'+staticProject+'/artifacts/'+staticArtifact+'/quality/manifest.json', root);
    const staticReview = async (previous) => eventually(async () => {
      const dialog = await staticView.dialog();
      if (!fs.existsSync(staticManifest)) return false;
      return read(staticManifest).reviews.find(item => item.run.reviewId !== previous && dialog.includes(item.run.reviewId)) || false;
    }, 'static finding review');
    await staticView.click(reviewLabel);
    const fresh = await staticReview();
    assert(fresh.run.findings.some(row => row.code === 'interactive-missing-name' && row.severity === 'error'));
    assert(fresh.run.diffs.every(row => row.baselineHash == null));
    await staticView.click(acceptLabel);
    const acceptedStaticRevision = await eventually(() => read(staticManifest).revisionId, 'static fixture baseline');
    await eventually(() => staticView.bodyHas('已接受当前画面为视觉基线'), 'static baseline accepted');
    await staticView.click('重新审查');
    const matched = await staticReview(fresh.run.reviewId);
    assert.equal(matched.run.baselineRevision, acceptedStaticRevision);
    assert.equal(matched.run.diffs.length, 3);
    assert(matched.run.diffs.every(row => row.changedRatio === 0 && row.meanDelta === 0 && row.passed));
    assert.equal(matched.run.deterministicPassed, false);
    const staticDialog = await staticView.dialog();
    assert(staticDialog.includes('静态检查发现的问题'));
    assert(staticDialog.includes('有按钮或链接缺少可访问名称'));
    for (const text of ['无基线','差异超出阈值','场景视口与静态检查均通过','存在差异或尚未建立基线','未发现可访问性 / 内容 / 语义问题']) {
      assert(!staticDialog.includes(text), text);
    }
    await eventually(async () => !(await staticView.bodyHas('已接受当前画面为视觉基线')), 'static baseline toast expires');
    const screenshot = await staticView.command('Page.captureScreenshot',{format:'png'});
    fs.writeFileSync(new URL('static-findings-review.png',root),Buffer.from(screenshot.data,'base64'));
    write('static-findings-evidence.json',{verifiedAt:new Date().toISOString(), oldBaseline:acceptedStaticRevision,
      matched:matched.run, visibleDialog:staticDialog, manifestSha256:digest(staticManifest)});
    write('superseded-baseline-evidence.json',{verifiedAt:new Date().toISOString(),project,artifact,
      ...seed,reopen:{pairs,timeline,requests,keyboardSelection:true,escapeDismissed:true,returnedFocus:reopenedFocus}});
  }
} finally {
  write(phase+'-network.json',requests);
  for (const ws of opened) ws.close();
}
