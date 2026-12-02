import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath, URL } from 'node:url'

import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

/**
 * The Rust build embeds dist/ in PingTracer.exe, and recompiles PingTracer (about a minute) whenever any file in
 * dist/ is newer than the last compile.  Vite rewrites every file on every build, so this plugin gives each file
 * whose content did not change its old timestamp back, and deletes the files the new build no longer has.
 */
function keepUnchangedTimestamps() {
	let outDir, publicDir
	const keep = new Set()
	let before = new Map() // file -> { content, atime, mtime } as they were before this build wrote them
	const sameContent = (file, content) => {
		try {
			return fs.readFileSync(file).equals(content)
		} catch {
			return false
		}
	}
	const listFiles = (dir) => fs.existsSync(dir) ? fs.readdirSync(dir, { recursive: true, withFileTypes: true })
		.filter((e) => e.isFile()).map((e) => path.join(e.parentPath, e.name)) : []
	return {
		name: 'keep-unchanged-timestamps',
		apply: 'build',
		config: () => ({ build: { emptyOutDir: false, copyPublicDir: false } }),
		configResolved(config) {
			outDir = path.resolve(config.root, config.build.outDir)
			publicDir = config.publicDir
		},
		buildStart() {
			keep.clear()
			before = new Map(listFiles(outDir).map((file) => {
				const stat = fs.statSync(file)
				return [file, { content: fs.readFileSync(file), atime: stat.atimeMs / 1000, mtime: stat.mtimeMs / 1000 }]
			}))
		},
		writeBundle(_options, bundle) {
			for (const name of Object.keys(bundle))
				keep.add(path.join(outDir, name))
			for (const [file, old] of before)
				if (keep.has(file) && sameContent(file, old.content))
					fs.utimesSync(file, old.atime, old.mtime)
			for (const src of listFiles(publicDir)) {
				const file = path.join(outDir, path.relative(publicDir, src))
				keep.add(file)
				const content = fs.readFileSync(src)
				if (!sameContent(file, content)) {
					fs.mkdirSync(path.dirname(file), { recursive: true })
					fs.writeFileSync(file, content)
				}
			}
			for (const file of listFiles(outDir))
				if (!keep.has(file))
					fs.rmSync(file)
		},
	}
}

// https://vite.dev/config/
export default defineConfig({
	plugins: [
		vue(),
		keepUnchangedTimestamps(),
	],
	server: {
		allowedHosts: ['localhost'],
		proxy: {
			'/ws': {
				target: 'https://localhost:8010',
				ws: true,
				secure: false,
			},
		},
	},
	resolve: {
		alias: {
			'@': fileURLToPath(new URL('./src', import.meta.url))
		},
	},
})
