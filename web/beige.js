// Runs a program made with beige in a web page.

// Macintosh key codes and characters
export const KEYS = {
	ArrowLeft: [123, 28], ArrowRight: [124, 29], ArrowUp: [126, 30], ArrowDown: [125, 31], Space: [49, 32], Enter: [36, 13],
	NumpadEnter: [76, 3], Tab: [48, 9], AltLeft: [58, 0], AltRight: [58, 0], ShiftLeft: [56, 0], ShiftRight: [56, 0],
}

/**
 * `program` is the address of its wasm file, and `key` is where localStorage keeps its progress. The screen fills the
 * window. `keys` are the ones that the program gets; the browser keeps the rest.
 */
export async function run({ canvas, program, key, keys = KEYS }) {
	const pen = canvas.getContext("2d"), dots = document.createElement("canvas"), dotsPen = dots.getContext("2d")

	let game
	try {
		const reply = await fetch(program)
		if (!reply.ok) throw new Error(`${program}: ${reply.status}`)
		game = (await WebAssembly.instantiate(await reply.arrayBuffer())).instance.exports
	} catch (e) {
		document.body.textContent = `${document.title} could not start. ${e.message}`
		throw e
	}
	const memory = (at, size) => new Uint8Array(game.memory.buffer, at, size)
	const bytes = (what, id = 0) => memory(game.bytes(what, id), game.size(what, id)).slice()

	// ---- progress: whatever bytes the program saves
	function start() {
		let saved = new Uint8Array()
		try { saved = Uint8Array.from(atob(localStorage[key] ?? ""), c => c.charCodeAt()) } catch {}
		const at = game.room(saved.length)
		memory(at, saved.length).set(saved)
		game.start()
		fitted = undefined // a new game has a screen of its own size
		fit()
	}
	function save() {
		try { localStorage[key] = btoa(String.fromCharCode(...bytes(0))) } catch (e) { console.warn("Progress can't be saved here.", e) }
	}

	// ---- the screen: every dot a whole number of the display's pixels, and as much desktop as fills the window
	let wide, tall, scale = 1, fitted
	function fit() {
		const ratio = devicePixelRatio || 1, now = [innerWidth, innerHeight, ratio].join()
		if (now === fitted) return
		fitted = now
		const leastWide = game.least_wide(), leastTall = game.least_tall()
		const across = innerWidth * ratio, down = innerHeight * ratio
		const most = Math.min(across / leastWide, down / leastTall)
		const by = most >= 1 ? Math.floor(most) : Math.max(.1, most) // only a tiny window has to shrink it
		wide = Math.max(leastWide, Math.ceil(across / by - .01))
		tall = Math.max(leastTall, Math.ceil(down / by - .01))
		dots.width = wide
		dots.height = tall
		// The canvas has the display's own pixels, and paint() does the scaling: Safari on iOS drops dots if CSS does it.
		canvas.width = Math.round(wide * by)
		canvas.height = Math.round(tall * by)
		pen.imageSmoothingEnabled = most < 1
		pen.imageSmoothingQuality = "high"
		scale = by / ratio
		canvas.style.width = canvas.width / ratio + "px"
		canvas.style.height = canvas.height / ratio + "px"
		game.resize(wide, tall)
		cursors.clear()
		shown = undefined
	}
	function paint() {
		dotsPen.putImageData(new ImageData(new Uint8ClampedArray(game.memory.buffer, game.frame(), wide * tall * 4), wide), 0, 0)
		pen.drawImage(dots, 0, 0, canvas.width, canvas.height)
	}

	// ---- cursors, from the 'CURS' resources
	const cursors = new Map()
	let shown
	function cursorStyle(id) {
		if (id < 0) return "none"
		if (id === 0) return "default"
		if (!cursors.has(id)) {
			const c = bytes(2, id), by = Math.min(8, Math.max(1, Math.round(scale))), art = document.createElement("canvas")
			art.width = art.height = 16 * by
			const a = art.getContext("2d")
			for (let v = 0; v < 16; v++) for (let h = 0; h < 16; h++) {
				const bit = from => c[from + v * 2 + (h >> 3)] >> (7 - h % 8) & 1
				if (!bit(0) && !bit(32)) continue
				a.fillStyle = bit(0) ? "#000" : "#fff"
				a.fillRect(h * by, v * by, by, by)
			}
			cursors.set(id, `url(${art.toDataURL()}) ${c[67] * by} ${c[65] * by}, crosshair`)
		}
		return cursors.get(id)
	}

	// ---- sound: effects at once, and the music a little ahead
	const RATE = 11127
	let audio, effect, effects = new Map(), music = [], musicAt = 0, cut = -1
	function wakeAudio() {
		audio ??= new AudioContext()
		if (audio.state !== "running" && !document.hidden) audio.resume()
	}
	function hush() {
		effect?.stop()
		effect = undefined
	}
	function play(id) {
		if (audio?.state !== "running") return
		if (!effects.has(id)) {
			const s = bytes(3, id), b = audio.createBuffer(1, s.length, RATE)
			b.copyToChannel(Float32Array.from(s, x => (x - 128) / 128), 0)
			effects.set(id, b)
		}
		hush()
		effect = new AudioBufferSourceNode(audio, { buffer: effects.get(id) })
		effect.connect(audio.destination)
		effect.start()
	}
	function feedMusic() {
		if (audio?.state !== "running") return
		if (cut !== game.music_cut()) {
			cut = game.music_cut()
			music.forEach(m => m.stop())
			music = []
			musicAt = 0
		}
		const count = Math.round(audio.sampleRate / 10)
		while (musicAt < audio.currentTime + .25) {
			const b = audio.createBuffer(1, count, audio.sampleRate), at = game.music(count, audio.sampleRate)
			b.copyToChannel(new Float32Array(game.memory.buffer, at, count), 0)
			const m = new AudioBufferSourceNode(audio, { buffer: b })
			m.connect(audio.destination)
			m.onended = () => { music = music.filter(x => x !== m) }
			musicAt = Math.max(musicAt, audio.currentTime + .02)
			m.start(musicAt)
			musicAt += count / audio.sampleRate
			music.push(m)
		}
	}

	async function copyPicture() {
		const art = document.createElement("canvas"), picture = new ImageData(new Uint8ClampedArray(bytes(1)), game.copied_wide())
		art.width = picture.width
		art.height = picture.height
		art.getContext("2d").putImageData(picture, 0, 0)
		try {
			const png = new Promise(done => art.toBlob(done))
			await navigator.clipboard.write([new ClipboardItem({ "image/png": png })])
		} catch (e) { console.warn("The picture can't be copied here.", e) }
	}

	// ---- mouse and keys
	const place = e => {
		const r = canvas.getBoundingClientRect()
		return [Math.floor((e.clientX - r.left) * wide / r.width), Math.floor((e.clientY - r.top) * tall / r.height)]
	}
	const other = e => +(e.altKey || e.shiftKey)
	canvas.addEventListener("pointerdown", e => {
		if (e.button || !e.isPrimary) return
		e.preventDefault()
		canvas.focus()
		canvas.setPointerCapture(e.pointerId)
		wakeAudio()
		game.mouse_down(...place(e), other(e))
	})
	addEventListener("pointermove", e => e.isPrimary && game.mouse_move(...place(e)))
	for (const up of ["pointerup", "pointercancel"]) addEventListener(up, e => {
		if (!e.isPrimary) return
		wakeAudio() // touch screens allow sound only from here
		game.mouse_up()
	})
	canvas.addEventListener("contextmenu", e => e.preventDefault())

	for (const [kind, down] of [["keydown", 1], ["keyup", 0]]) addEventListener(kind, e => {
		const k = keys[e.code]
		if (!k || e.metaKey || e.ctrlKey) return
		e.preventDefault()
		wakeAudio()
		game.key(...k, down, +e.repeat, other(e))
	})
	function letGo() {
		game.mouse_up()
		for (const k of Object.values(keys)) game.key(...k, 0, 0, 0)
	}
	addEventListener("blur", letGo)
	document.addEventListener("visibilitychange", () => {
		letGo()
		game.away(+document.hidden)
		if (document.hidden) audio?.suspend()
		else if (audio) wakeAudio()
		step()
	})

	// ---- sixty ticks a second, whatever the display does
	function step() {
		if (!game.tick()) { // it has quit; begin again at the title
			start()
			game.tick()
		}
		for (let o; (o = game.order());) {
			if (o === 1) hush()
			else if (o === 2) save()
			else if (o === 3) copyPicture()
			else play(game.order_id())
		}
	}
	let last = performance.now(), owed = 0
	function run(now) {
		owed = Math.min(owed + (now - last) * .06, 6)
		last = now
		if (owed >= 1) {
			fit() // the window may have changed, or moved to another display
			for (; owed >= 1; owed--) step()
			paint()
			const c = game.cursor()
			if (c !== shown) canvas.style.cursor = cursorStyle(shown = c)
			feedMusic()
		}
		requestAnimationFrame(run)
	}
	start()
	canvas.focus()
	requestAnimationFrame(run)
}
