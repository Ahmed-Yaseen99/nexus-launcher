import { describe, expect, it } from 'vitest';
import { spawnGameProcess } from './game-process.js';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';

const delay = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
async function ready(check: () => boolean) {
  for (let i = 0; i < 150; i++) { if (check()) return; await delay(10); }
  throw new Error('Fixture did not become ready');
}

describe('game process', () => {
  it('launches directly and monitors output and exit status', async () => {
    const lines: string[] = [];
    const game = await spawnGameProcess('printf', ['game output\n'], { onLine: (line) => lines.push(line) });
    const result = await game.result;
    expect(result.code).toBe(0);
    expect(result.output).toContain('game output');
    expect(lines).toContain('game output');
    await game.cleanup();
  });

  it('stops the game process group without signalling unrelated processes', async () => {
    const other = spawn(process.execPath, ['-e', 'setInterval(()=>{},1000)'], { stdio: 'ignore' });
    const lines: string[] = [];
    const game = await spawnGameProcess(process.execPath, ['-e', `
      const {spawn}=require('child_process');
      const c=spawn(process.execPath,['-e',"process.on('SIGINT',()=>{console.log('CHILD_STOP');process.exit(0)});console.log('CHILD_READY');setInterval(()=>{},1000)"],{stdio:['ignore','inherit','inherit']});
      process.on('SIGINT',()=>{console.log('PARENT_STOP');c.once('exit',()=>process.exit(0))});
      setInterval(()=>{},1000);
    `], { onLine: (line) => lines.push(line) });
    try {
      await ready(() => lines.includes('CHILD_READY'));
      await game.stop();
      expect((await game.result).code).toBe(0);
      expect(lines).toContain('CHILD_STOP');
      expect(lines).toContain('PARENT_STOP');
      expect(other.exitCode).toBeNull();
      expect(other.signalCode).toBeNull();
    } finally { await game.forceStop(); await game.cleanup(); other.kill('SIGTERM'); await once(other, 'close'); }
  });

  it('finishes after actual backend exit despite an inherited pipe and cleans its helper', async () => {
    const game = await spawnGameProcess(process.execPath, ['-e', `
      require('child_process').spawn(process.execPath,['-e','setInterval(()=>{},1000)'],{stdio:['ignore','inherit','inherit']});
      console.log('BACKEND_DONE');process.exit(7);
    `], { outputDrainMs: 50 });
    try {
      expect((await game.result).code).toBe(7);
      expect(game.child.exitCode).toBe(7);
      await game.cleanup();
      expect(() => process.kill(-game.child.pid!, 0)).toThrow();
    } finally { await game.forceStop(); }
  });

  it('force-stops through the exact prefix control and kills a signal-resistant group', async () => {
    const directory = await mkdtemp(path.join(tmpdir(), 'nexus-game-stop-'));
    const marker = path.join(directory, 'prefix-control');
    const lines: string[] = [];
    const game = await spawnGameProcess(process.execPath, ['-e', "process.on('SIGINT',()=>{});process.on('SIGTERM',()=>{});console.log('READY');setInterval(()=>{},1000)"], {
      onLine: (line) => lines.push(line),
    }, { stopPrefix: { command: process.execPath, args: ['-e', 'require("fs").writeFileSync(process.argv[1],"stopped")', marker] } });
    try {
      await ready(() => lines.includes('READY'));
      await game.forceStop();
      await game.result;
      expect(await readFile(marker, 'utf8')).toBe('stopped');
      expect(game.child.signalCode).toBe('SIGKILL');
    } finally { await game.cleanup(); await rm(directory, { recursive: true, force: true }); }
  });

  it('runs stopPrefix during cleanup when stop() triggers an immediate SIGINT exit', async () => {
    const directory = await mkdtemp(path.join(tmpdir(), 'nexus-game-stop-immediate-'));
    const marker = path.join(directory, 'prefix-stops');
    const lines: string[] = [];
    const game = await spawnGameProcess(process.execPath, ['-e', "process.on('SIGINT',()=>process.exit(130));console.log('READY');setInterval(()=>{},1000)"], {
      onLine: (line) => lines.push(line),
    }, { stopPrefix: { command: process.execPath, args: ['-e', 'require("fs").appendFileSync(process.argv[1],"x\\n")', marker] } });
    try {
      await ready(() => lines.includes('READY'));
      await game.stop();
      expect((await game.result).code).toBe(130);
      await game.cleanup();
      expect(await readFile(marker, 'utf8')).toBe('x\n');
    } finally { await game.cleanup(); await rm(directory, { recursive: true, force: true }); }
  });

  it('runs stopPrefix during cleanup after an abnormal non-zero exit', async () => {
    const directory = await mkdtemp(path.join(tmpdir(), 'nexus-game-abnormal-'));
    const marker = path.join(directory, 'prefix-stops');
    const game = await spawnGameProcess(process.execPath, ['-e', 'process.exit(3)'], {}, {
      stopPrefix: { command: process.execPath, args: ['-e', 'require("fs").appendFileSync(process.argv[1],"x\\n")', marker] },
    });
    try {
      expect((await game.result).code).toBe(3);
      await game.cleanup();
      expect(await readFile(marker, 'utf8')).toBe('x\n');
    } finally { await game.cleanup(); await rm(directory, { recursive: true, force: true }); }
  });

  it('does not run stopPrefix during cleanup after a clean code 0 exit', async () => {
    const directory = await mkdtemp(path.join(tmpdir(), 'nexus-game-clean-'));
    const marker = path.join(directory, 'prefix-stops');
    const game = await spawnGameProcess(process.execPath, ['-e', 'process.exit(0)'], {}, {
      stopPrefix: { command: process.execPath, args: ['-e', 'require("fs").appendFileSync(process.argv[1],"x\\n")', marker] },
    });
    try {
      expect((await game.result).code).toBe(0);
      await game.cleanup();
      await expect(readFile(marker, 'utf8')).rejects.toMatchObject({ code: 'ENOENT' });
    } finally { await game.cleanup(); await rm(directory, { recursive: true, force: true }); }
  });

  it('treats idle wineserver -k exit code 1 as clean, runs stopPrefix once, and rejects code 2', async () => {
    const directory = await mkdtemp(path.join(tmpdir(), 'nexus-game-idle-stop-'));
    const marker = path.join(directory, 'prefix-stops');
    const lines: string[] = [];
    const idleGame = await spawnGameProcess(process.execPath, ['-e', "console.log('READY');setInterval(()=>{},1000)"], {
      onLine: (line) => lines.push(line),
    }, { stopPrefix: { command: process.execPath, args: ['-e', 'require("fs").appendFileSync(process.argv[1],"x\\n");process.exit(1)', marker] } });
    try {
      await ready(() => lines.includes('READY'));
      await idleGame.forceStop();
      await idleGame.result;
      await idleGame.cleanup();
      expect(await readFile(marker, 'utf8')).toBe('x\n');

      const failingGame = await spawnGameProcess(process.execPath, ['-e', 'setInterval(()=>{},1000)'], {}, {
        stopPrefix: { command: process.execPath, args: ['-e', 'process.exit(2)'] },
      });
      await expect(failingGame.forceStop()).rejects.toThrow("Could not stop the game's Wine prefix");
      await failingGame.result;
    } finally { await idleGame.cleanup(); await rm(directory, { recursive: true, force: true }); }
  });
});
