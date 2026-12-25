const { invoke } = window.__TAURI__.core;

async function startRenderA(osuDir, replayPath, outputDir) {
  return await invoke("run_danser_render", {
    osuDir,
    replayPath,
    outputDir,
  });
}