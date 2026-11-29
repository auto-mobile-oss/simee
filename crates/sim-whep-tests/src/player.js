// A minimal WHEP player for the tests, installed into a blank page. It is the browser half of
// what MediaMTX's own page does (RFC 9725 / draft-ietf-wish-whep: POST an SDP offer, 201 with the
// answer and a Location), plus the measuring the tests read: time marks on the clock the Rust side
// uses (epoch milliseconds), the video's playback quality, `inbound-rtp` stats, and a small
// sample of the picture. Nothing here is the test's judgement; the Rust side decides.
(() => {
  const now = () => performance.timeOrigin + performance.now();
  const state = { marks: {}, pc: null, video: null, location: null, frames: 0, session: 0 };
  const mark = (name) => { if (!(name in state.marks)) state.marks[name] = now(); };

  const video = document.createElement('video');
  video.muted = true;
  video.autoplay = true;
  video.playsInline = true;
  video.style.cssText = 'width:360px;height:640px;background:#000';
  document.body.append(video);
  state.video = video;

  const canvas = document.createElement('canvas');
  canvas.width = 8;
  canvas.height = 8;
  const context = canvas.getContext('2d', { willReadFrequently: true });

  const gathered = (pc) => new Promise((resolve) => {
    if (pc.iceGatheringState === 'complete') return resolve();
    const done = () => { if (pc.iceGatheringState === 'complete') { pc.removeEventListener('icegatheringstatechange', done); resolve(); } };
    pc.addEventListener('icegatheringstatechange', done);
    setTimeout(resolve, 2000);
  });

  // Starts a session on `url` (a WHEP endpoint) and resolves once MediaMTX has answered: media
  // may not be flowing yet. A session already running is ended first.
  async function start(url) {
    await stop();
    state.marks = {};
    state.frames = 0;
    const session = ++state.session;
    mark('whep_requested');
    const pc = new RTCPeerConnection({ iceServers: [] });
    state.pc = pc;
    pc.addTransceiver('video', { direction: 'recvonly' });
    pc.ontrack = (event) => {
      mark('track');
      video.srcObject = event.streams[0] || new MediaStream([event.track]);
      video.play().catch(() => {});
    };
    pc.onconnectionstatechange = () => {
      console.log('connectionState ' + pc.connectionState);
      if (pc.connectionState === 'connected') mark('whep_connected');
    };
    await pc.setLocalDescription(await pc.createOffer());
    await gathered(pc);
    const response = await fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/sdp' },
      body: pc.localDescription.sdp,
    });
    if (response.status !== 201) throw new Error('WHEP ' + response.status + ': ' + (await response.text()));
    const location = response.headers.get('Location');
    state.location = location ? new URL(location, url).href : null;
    await pc.setRemoteDescription({ type: 'answer', sdp: await response.text() });
    mark('whep_answered');
    const onFrame = (_now, metadata) => {
      state.frames = metadata.presentedFrames;
      mark('first_decoded_frame');
      if (state.session === session) video.requestVideoFrameCallback(onFrame);
    };
    video.requestVideoFrameCallback(onFrame);
    return state.location;
  }

  // Ends the session: the WHEP DELETE when the server let the page read its Location, and the
  // peer connection closed either way.
  async function stop() {
    state.session++;
    const { pc, location } = state;
    state.pc = null;
    state.location = null;
    if (location) { try { await fetch(location, { method: 'DELETE' }); } catch (_) { /* the close below ends it */ } }
    if (pc) pc.close();
    video.srcObject = null;
  }

  // What the page shows now: marks, connection state, the video element's own counters (the
  // playback quality's `totalVideoFrames` is what a viewer's player would call its frame count)
  // and the `inbound-rtp` report.
  async function snapshot() {
    const quality = video.getVideoPlaybackQuality();
    let inbound = null;
    if (state.pc) {
      const report = await state.pc.getStats();
      report.forEach((stats) => { if (stats.type === 'inbound-rtp' && stats.kind === 'video') inbound = JSON.parse(JSON.stringify(stats)); });
    }
    return {
      at: now(),
      marks: state.marks,
      connection: state.pc ? state.pc.connectionState : 'closed',
      video: {
        width: video.videoWidth,
        height: video.videoHeight,
        readyState: video.readyState,
        paused: video.paused,
        currentTime: video.currentTime,
        totalVideoFrames: quality.totalVideoFrames,
        droppedVideoFrames: quality.droppedVideoFrames,
        corruptedVideoFrames: quality.corruptedVideoFrames,
        presentedFrames: state.frames,
      },
      inbound,
    };
  }

  // The picture, shrunk to an 8x8 grid: the mean colour of the whole frame and of each cell
  // (row-major, [r, g, b]). `null` before the video has a frame.
  function sample() {
    if (video.videoWidth === 0 || video.readyState < 2) return null;
    context.drawImage(video, 0, 0, canvas.width, canvas.height);
    const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
    const cells = [];
    const mean = [0, 0, 0];
    for (let i = 0; i < data.length; i += 4) {
      cells.push([data[i], data[i + 1], data[i + 2]]);
      for (let c = 0; c < 3; c++) mean[c] += data[i + c] / (data.length / 4);
    }
    return { at: now(), mean, cells };
  }

  window.simeeWhep = { start, stop, snapshot, sample };
})();
