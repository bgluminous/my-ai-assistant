"""Render the production storage wizard against an isolated desktop bridge (Selenium + Chrome)."""
import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
from threading import Thread

from selenium import webdriver
from selenium.webdriver.chrome.service import Service
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys
from selenium.webdriver.support.ui import WebDriverWait

SRC = Path(__file__).resolve().parents[1] / "src"
BRIDGE = """
import {initializeLanguage} from './i18n.js';
import {initStorageUpgrade} from './storage_upgrade.js';
const q=new URLSearchParams(location.search), handlers=new Map();
let revision=1, finish;
window.publish=(phase,fields={})=>{
  const v={phase,revision:++revision,oldBytes:191397888,...fields};
  handlers.get('storage-upgrade-progress')?.({payload:v});return v;
};
window.reply=(phase,fields)=>finish(window.publish(phase,fields));
window.showMain=()=>handlers.get('main-window-shown')?.({});
window.__TAURI__={event:{listen:async(name,fn)=>{handlers.set(name,fn);return ()=>handlers.delete(name);}},
  core:{invoke:async(name,args)=>{
    if(name==='launch_info')return {silentStart:q.has('silent')};
    if(name==='ui_language_get'){
      const lang=q.get('lang')||'en', pack=await (await fetch('./locales/'+lang+'.json')).json();
      return {...pack,preference:lang,languages:[{locale:lang,name:pack.name}]};
    }
    if(name==='storage_upgrade_status')return {phase:q.get('phase')||'pending',revision,oldBytes:191397888};
    if(name==='storage_upgrade_start'){
      window.lastArchive=args.archive;window.publish(args.archive?'choosing':'running');
      return new Promise(resolve=>{finish=resolve;});
    }
    throw Error(name);
  }}};
document.documentElement.dataset.theme=q.get('theme')||'dark';
await initializeLanguage();
await initStorageUpgrade(()=>{window.businessStarted=true;});
window.wizardReady=true;
"""
class Handler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/fixture":
            data = (SRC / "index.html").read_bytes().replace(b'src="bootstrap.js"', b'src="wizard-test.js"')
            mime = "text/html"
        elif path == "/wizard-test.js":
            data, mime = BRIDGE.encode(), "text/javascript"
        else:
            return super().do_GET()
        self.send_response(200)
        self.send_header("Content-Type", mime + "; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def run(browser, url, out):
    wait = WebDriverWait(browser, 8)
    js = browser.execute_script
    get = lambda name: browser.find_element(By.ID, "storage-" + name)
    def open_page(query):
        browser.get(url + "/fixture?" + query)
        wait.until(lambda _: js("return !!window.wizardReady"))
    def snap(name):
        browser.execute_async_script("""
          const done=arguments[0], animations=document.querySelector('#storage-upgrade').getAnimations({subtree:true});
          Promise.all(animations.filter(a=>a.effect.getTiming().iterations!==Infinity).map(a=>a.finished.catch(()=>{})))
            .then(()=>requestAnimationFrame(()=>done()));
        """)
        if out:
            browser.save_screenshot(str(out / (name + ".png")))
    def rect(element):
        return js("const r=arguments[0].getBoundingClientRect();return [r.x,r.y,r.width,r.height];",element)

    for lang, theme in [("zh-CN","dark"),("en","light")]:
        open_page("lang="+lang+"&theme="+theme)
        assert js("return document.querySelector('#storage-upgrade').open")
        wait.until(lambda _: get("old-size").text == "182.53 MiB", js("return document.querySelector('#storage-old-size').textContent"))
        assert js("return document.activeElement.id") == "storage-start"
        get("start").send_keys(Keys.ESCAPE)
        assert js("return document.querySelector('#storage-upgrade').open && !window.businessStarted")
        assert not browser.find_elements(By.ID,"storage-later")
        snap(lang+"-choice")
        get("export").click()
        assert js("return window.lastArchive")
        js("window.reply('pending')")
        wait.until(lambda _: get("export").is_displayed())
        with_archive = lang == "en"
        get("export" if with_archive else "start").click()
        assert js("return window.lastArchive") == with_archive
        js("window.publish('running',{progress:{stage:'convert',done:100,total:1000}})")
        wait.until(lambda _: get("percent").text == "10%")
        assert js("return [...document.querySelectorAll('.storage-steps li')].findIndex(s=>s.getAttribute('aria-current')==='step')") == 1
        box = rect(get("progress"))
        js("window.publish('running',{progress:{stage:'convert',done:750,total:1000}})")
        assert rect(get("progress")) == box
        assert get("count").text
        snap(lang+"-work")
        js("window.publish('running',{progress:{stage:'verify',done:100,total:200}})")
        assert js("return document.querySelectorAll('.storage-steps [data-state=done]').length") == 2
        js("""window.reply('complete',{outcome:{oldBytes:191397888,newBytes:71598080,
          archivePath:arguments[0]?'history.zip':null,archiveBytes:arguments[0]?43000000:null}})""", with_archive)
        wait.until(lambda _: get("finish").is_displayed())
        wait.until(lambda _: "62.6%" in get("ratio").text)
        assert get("zip").is_displayed() == with_archive
        assert js("return document.querySelectorAll('.storage-steps [data-state=done]').length") == 3
        assert abs(rect(get("after-bar"))[2] / rect(get("before-bar"))[2] - 71598080 / 191397888) < .002
        assert js("return document.activeElement.id") == "storage-finish"
        snap(lang+"-result")
        get("finish").send_keys(Keys.ENTER)
        assert js("return window.businessStarted && !document.querySelector('#storage-upgrade').open")

    browser.execute_cdp_cmd("Emulation.setEmulatedMedia",{"features":[{"name":"prefers-reduced-motion","value":"reduce"}]})
    browser.execute_cdp_cmd("Emulation.setDeviceMetricsOverride",{"width":420,"height":560,"deviceScaleFactor":1.5,"mobile":False})
    open_page("lang=en&theme=light&silent=1")
    assert not js("return document.querySelector('#storage-upgrade').open")
    js("window.showMain()")
    wait.until(lambda _: get("start").is_displayed())
    assert js("return getComputedStyle(document.querySelector('#storage-upgrade')).animationName") == "none"
    assert js("const d=document.querySelector('#storage-upgrade');return d.scrollWidth<=d.clientWidth")
    get("start").click()
    js("window.reply('failed',{error:'storage_full'})")
    wait.until(lambda _: get("error").is_displayed())
    assert "disk" in get("error").text.lower()
    snap("narrow-error")
    get("start").send_keys(Keys.ESCAPE)
    js("window.showMain()")
    assert js("return document.querySelector('#storage-upgrade').open && !window.businessStarted")
    open_page("phase=ready")
    assert not js("return document.querySelector('#storage-upgrade').open")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--chrome")
    parser.add_argument("--driver")
    parser.add_argument("--screenshots",type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True,exist_ok=True)
    os.environ["NO_PROXY"] = "localhost,127.0.0.1"
    options = webdriver.ChromeOptions()
    if args.chrome:
        options.binary_location = args.chrome
    for flag in ("--headless=new","--disable-gpu","--disable-background-networking","--disable-extensions","--window-size=1120,800","--no-first-run"):
        options.add_argument(flag)
    with ThreadingHTTPServer(("127.0.0.1",0),partial(Handler,directory=str(SRC))) as server:
        thread=Thread(target=server.serve_forever,daemon=True)
        thread.start()
        try:
            with webdriver.Chrome(service=Service(executable_path=args.driver), options=options) as browser:
                run(browser,"http://127.0.0.1:"+str(server.server_port),args.screenshots)
        finally:
            server.shutdown()
            thread.join()
    print("Passed dark/light, Chinese/English, export cancellation, real progress, sizes, keyboard, silent launch, retry, scaling and reduced motion.")
