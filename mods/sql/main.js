import { View, div } from "gpui-kit";
import { h_flex, v_flex, Input, InputState, Editor, EditorState, ScrollHandle } from "gpui-base";
import { appHome, checking, exec, nextCommand, notify, panes, pickFiles, readTextFile, settings, theme, window } from "herdr";
import { Client } from "./transport.js";
import { complete } from "./completion.js";
import { renderResults } from "./results.js";
import { checkUpdate, newer } from "./updates.js";

const key = (...parts) => JSON.stringify(parts);
const message = e => e?.message || String(e);
const label = (text, color = theme().muted) => div().text_color(color).text_size(11).child(text);
const engineName = engine => engine === "sqlite" ? "SQLite" : "PostgreSQL";
const dialectName = dialect => dialect === "ansi" ? "ANSI" : engineName(dialect);
const isTransaction = tab => /transaction/i.test(tab.state);
const stateLabel = state => state.charAt(0).toUpperCase() + state.slice(1);
const rangeOf = editor => {
  const {start, end} = editor.selected_range();
  return {start: Math.min(start, end), end: Math.max(start, end)};
};
const schemaName = schema => typeof schema === "string" ? schema : schema.name;
const zoom = () => settings().zoom || 1;

function button(id, text, action, {disabled = false, primary = false, selected = false} = {}) {
  const t = theme();
  const active = primary || selected;
  return div().id(id).h(26).flex_none().px(8).flex().items_center().rounded(4)
    .bg(active ? t.accent : disabled ? t.chrome : t.raised)
    .text_color(active ? t.accent_foreground : disabled ? t.dim : t.foreground)
    .when(!disabled, e => e.cursor_pointer().hover(s => s.bg(active ? t.accent : t.hover))
      .on_click((_event, cx) => action(cx))).child(selected ? `✓ ${text}` : text);
}

function input(state, title, more = null) {
  const t = theme();
  return v_flex().gap(4).child(label(title))
    .child(h_flex().gap(5).items_center().child(Input.new(state).flex_1().min_w(0).h(32).px(9)
      .rounded(4).border_1().border_color(t.input).bg(t.background).text_color(t.foreground))
      .when(more != null, e => e.child(more)));
}

function bar() {
  const t = theme();
  return h_flex().flex_none().w_full().min_w(0).items_center().gap(6).px(8).py(5)
    .bg(t.chrome).border_b(1).border_color(t.border);
}

function scroll(id, content) {
  return div().flex_1().min_h(0).min_w(0).relative()
    .child(div().id(id).absolute().inset_0().overflow_y_scroll().child(content));
}

function treeRow(id, indent, symbol, text, detail, selected, action) {
  const t = theme();
  return h_flex().id(id).h(25).flex_none().w_full().pl(6 + indent * 13).pr(6).gap(5).items_center()
    .rounded(3).when(selected, e => e.bg(t.selected)).hover(s => s.bg(t.hover)).cursor_pointer()
    .on_click((_event, cx) => action(cx)).child(div().w(12).flex_none().text_color(t.muted).child(symbol))
    .child(div().flex_1().min_w(0).truncate().child(text))
    .when(Boolean(detail), e => e.child(label(detail)));
}

export default class Workbench extends View {
  init(_props, cx) {
    this.handle = cx.focus_handle();
    this.suggestionHandle = cx.focus_handle();
    this.suggestionScroll = ScrollHandle.new();
    this.profiles = [];
    this.tabs = [];
    this.active = null;
    this.selectedSource = null;
    this.selectedObject = null;
    this.serial = 0;
    this.cache = new Map();
    this.generations = new Map();
    this.expanded = new Set();
    this.profilesLoading = false;
    this.profilesError = "";
    this.notice = "";
    this.form = null;
    this.prompt = null;
    this.completion = null;
    this.size = {width: 1000, height: 650};
    this.workHeight = 570;
    this.explorerOverride = null;
    this.drag = null;
    this.closed = false;
    this.client = null;
    this.update = {installed:null,latest:null,checking:false,installing:false,status:""};
    if (checking()) return;
    this.connectClient(cx);
    this.refreshProfiles(cx);
    this.checkUpdates(false,cx);
    cx.spawn(async cx => {
      while (!this.closed) {
        const command = await nextCommand();
        if (command === "focus") {
          const tab = this.activeTab();
          if (this.form || this.prompt) this.handle.focus();
          else if (tab?.kind === "console") tab.editor.focus();
          else this.handle.focus();
          this.refreshProfiles(cx);
        }
      }
    });
  }

  checkUpdates(manual,cx) {
    if (checking() || this.update.checking || this.update.installing) return;
    this.update.checking = true;
    if (manual) this.update.status = "";
    cx.notify();
    cx.spawn(async cx => {
      try {
        const previous = this.update.latest;
        const result = await checkUpdate(manual);
        Object.assign(this.update,result);
        if (newer(result.latest,result.installed)) {
          if (!manual && result.fresh && previous !== result.latest) notify({title:`SQL workbench update ${result.latest} available`,body:`Installed: ${result.installed}. Open SQL workbench to install.`,level:"info"});
          this.update.status = manual ? result.error || "" : "";
        } else if (manual) this.update.status = result.error || (result.installed ? `SQL ${result.installed} is up to date.` : "Source build: install a release to enable updates.");
      } catch(e) { if (manual) this.update.status = message(e); }
      finally { this.update.checking = false; if (!this.closed) cx.notify(); }
    });
  }

  updateBlocker() {
    if (this.tabs.length || this.form || this.prompt) return "Close all SQL consoles and object tabs, saving drafts and finishing transactions first.";
    if (panes().filter(p=>p.mod==="sql").length !== 1) return "Close all other SQL workbench panes before installing an update.";
    return "";
  }

  confirmUpdate(cx) {
    if (this.update.installing || !newer(this.update.latest,this.update.installed)) return;
    const blocked = this.updateBlocker();
    if (blocked) { this.update.status = blocked; cx.notify(); return; }
    const latest = this.update.latest;
    this.ask({title:`Install SQL workbench ${latest}?`,body:`Installed: ${this.update.installed}. Herdr will reload this workbench. Saved data sources and drafts are retained. Do not open another SQL workbench during installation.`,actions:[
      ["Install update",cx=>this.installUpdate(latest,cx)]
    ]},cx);
  }

  async installUpdate(latest,cx) {
    const blocked = this.updateBlocker();
    if (blocked) { this.update.status = blocked; cx.notify(); return; }
    if (this.update.installing || !newer(latest,this.update.installed)) return;
    this.update.installing = true;
    this.update.status = "Downloading and verifying update…";
    cx.notify();
    const home = appHome();
    const command = (mode,stage) => exec("env",[`HERDR_APP_HOME=${home}`,"bash",`${home}/data/sql/bin/install.sh`,latest,mode,...(stage?[stage]:[])],{timeout:180000});
    let stage;
    try {
      const prepared = await command("--prepare");
      if (prepared.code !== 0) throw Error(prepared.stderr || "Update download failed");
      stage = prepared.stdout.trim();
      if (!stage) throw Error("Update installer did not return a staging directory");
      if (this.closed) return;
      const blocked = this.updateBlocker();
      if (blocked) throw Error(blocked);
      this.update.status = "Installing update…";
      cx.notify();
      const applied = await command("--apply",stage);
      stage = null;
      if (applied.code !== 0) throw Error(applied.stderr || "Update installation failed");
      this.update.installed = latest;
      this.update.status = `SQL ${latest} installed.`;
    } catch(e) { this.update.status = message(e); }
    finally {
      if (stage) try { await command("--discard",stage); } catch {}
      this.update.installing = false;
      if (!this.closed) cx.notify();
    }
  }

  connectClient(cx) {
    if (this.client && !this.client.closed) return;
    this.client = new Client(error => {
      if (this.closed) return;
      for (const tab of this.tabs) {
        if (tab.kind !== "console") continue;
        if (tab.running) tab.notice = "Connection lost during execution. The outcome may be unknown.";
        tab.running = false;
        tab.run = null;
        tab.state = "disconnected";
        tab.needsReconnect = true;
      }
      for (const profile of this.profiles) this.invalidateSource(profile.id);
      this.completion = null;
      this.notice = `Connection to the SQL helper lost: ${message(error)}. Reconnect consoles before running again.`;
      cx.notify();
    });
  }

  restartClient(cx) {
    cx.spawn(async cx => {
      this.connectClient(cx);
      this.refreshProfiles(cx);
      for (const p of this.profiles) this.refreshSource(p.id,cx);
    });
  }

  activeTab() { return this.tabs.find(t => t.id === this.active); }
  profile(source) { return this.profiles.find(p => p.id === source); }
  generation(source) { return this.generations.get(source) || 0; }
  request(op, args, onResult) { return this.client.request(op, args, onResult); }

  refreshProfiles(cx) {
    if (this.profilesLoading || this.closed) return;
    this.profilesLoading = true;
    this.profilesError = "";
    cx.notify();
    cx.spawn(async cx => {
      try {
        const client = this.client;
        const request = client.request("profiles", {});
        const timer = cx.timer.after(20000, timerCx => {
          if (!client.pending.has(request.id)) return;
          const error = new Error("Loading data sources timed out");
          if (!client.authenticated) client.fail(error);
          else client.expire(request.id, error);
          this.profilesLoading = false;
          this.profilesError = error.message;
          timerCx.notify();
        });
        let profiles;
        try { profiles = await request; }
        finally { timer.cancel(); }
        this.applyProfiles(profiles, cx);
      } catch (e) { this.profilesError = message(e); }
      finally { this.profilesLoading = false; cx.notify(); }
    });
  }

  applyProfiles(profiles, cx) {
    const before = this.profiles;
    this.profiles = profiles;
    for (const p of before) {
      const next = this.profile(p.id);
      if (!next) this.detachSource(p.id, cx);
      else if (key(p) !== key(next)) this.sourceChanged(p.id, cx);
    }
    if (!this.profile(this.selectedSource)) this.selectedSource = profiles[0]?.id || null;
  }

  sourceChanged(source, cx) {
    for (const tab of this.tabs) if (tab.source === source && tab.kind === "console") {
      tab.settingsChanged = true;
    }
    this.refreshSource(source, cx);
  }

  detachSource(source, cx) {
    this.invalidateSource(source);
    for (const tab of this.tabs) {
      if (tab.source !== source || tab.kind !== "console") continue;
      tab.state = "disconnected";
      tab.needsReconnect = true;
      tab.run = null;
      tab.running = false;
      cx.spawn(async cx => {
        try { await this.request("disconnect", {console: tab.id}); }
        catch (e) { tab.notice = message(e); }
        cx.notify();
      });
    }
  }

  invalidateSource(source) {
    this.generations.set(source, this.generation(source) + 1);
    for (const [id, entry] of this.cache) if (entry.source === source) this.cache.delete(id);
    if (this.completion?.tab.source === source) this.completion = null;
  }

  cached(op, source, schema, name) { return this.cache.get(key(op,source,schema,name)); }

  load(op, source, schema, name, cx, retry = false) {
    const id = key(op,source,schema,name), existing = this.cache.get(id);
    if (existing && !(retry && existing.error)) return existing.promise;
    const entry = {source, loading:true, value:null, error:null};
    this.cache.set(id, entry);
    const args = {source};
    if (schema != null) args.schema = schema;
    if (name != null) args.name = name;
    entry.promise = this.request(op,args).then(value => {
      if (this.cache.get(id) !== entry) throw new Error("Catalog changed. Retry.");
      entry.value = value;
      return value;
    }).catch(e => {
      entry.error = message(e);
      throw e;
    }).finally(() => { entry.loading = false; if (!this.closed) cx.notify(); });
    return entry.promise;
  }

  fetchBranch(op, source, schema, name, cx) {
    cx.spawn(async cx => {
      try { await this.load(op,source,schema,name,cx,true); }
      catch (_) { /* The branch renders its error. */ }
    });
    cx.notify();
  }

  refreshSource(source,cx) {
    if (!this.profile(source)) return;
    const schemasExpanded = this.expanded.has(key("schemas",source));
    const draftsExpanded = this.expanded.has(key("drafts",source));
    this.invalidateSource(source);
    if (schemasExpanded) cx.spawn(async cx => {
      try {
        const schemas = await this.load("schemas",source,undefined,undefined,cx);
        for (const row of schemas) {
          const schema = schemaName(row);
          if (this.expanded.has(key("objects",source,schema))) this.fetchBranch("objects",source,schema,undefined,cx);
        }
      } catch (_) { /* The branch renders its error. */ }
    });
    if (draftsExpanded) this.fetchBranch("drafts",source,undefined,undefined,cx);
    for (const tab of this.tabs) if (tab.kind === "object" && tab.source === source) {
      tab.results = [];
      tab.previewError = "";
      this.fetchBranch("describe",source,tab.schema,tab.name,cx);
    }
    cx.notify();
  }

  toggleBranch(op,source,schema,cx) {
    const id = schema == null ? key(op,source) : key(op,source,schema);
    this.selectedSource = source;
    this.selectedObject = null;
    if (this.expanded.has(id)) this.expanded.delete(id);
    else { this.expanded.add(id); this.fetchBranch(op,source,schema,undefined,cx); }
    cx.notify();
  }

  showForm(profile,cx,credentialsOnly = false) {
    if (this.form?.busy || this.prompt) return;
    this.releaseForm();
    const p = profile || {name:"",engine:"sqlite",dialect:"sqlite",path:"",host:"localhost",port:5432,database:"",user:"",sslmode:"verify-full",sslrootcert:""};
    const fields = {};
    for (const field of ["name","path","host","port","database","user","sslrootcert","password"]) {
      fields[field] = InputState.new({value: String(p[field] ?? (field === "port" ? 5432 : field === "host" ? "localhost" : ""))});
    }
    fields.password.set_masked(true);
    this.form = {id:profile?.id, engine:p.engine, dialect:p.dialect, sslmode:p.sslmode || "verify-full", fields, credentialsOnly, busy:false, error:"", status:"", sourceName:p.name};
    this.completion = null;
    cx.notify();
  }

  releaseForm() {
    if (this.form) for (const state of Object.values(this.form.fields)) state.release();
    this.form = null;
  }

  formProfile(form) {
    const f = form.fields;
    const p = {name:f.name.value(),engine:form.engine,dialect:form.dialect};
    if (form.id) p.id = form.id;
    if (form.engine === "sqlite") p.path = f.path.value();
    else Object.assign(p,{host:f.host.value(),port:Number(f.port.value()),database:f.database.value(),user:f.user.value(),sslmode:form.sslmode,sslrootcert:f.sslrootcert.value()});
    return p;
  }

  submitForm(op,cx) {
    const form = this.form;
    if (!form || form.busy) return;
    form.busy = op;
    form.error = "";
    form.status = "";
    cx.notify();
    cx.spawn(async cx => {
      try {
        const profile = this.formProfile(form);
        const password = form.fields.password.value();
        const args = op === "credentials" ? {source:form.id,password} : {profile,password};
        const client = this.client;
        const request = client.request(op,args);
        if (op === "test") cx.spawn(async timer => {
          await timer.sleep(20000);
          client.expire(request.id,new Error("Connection test timed out. Check the host, port, SSL settings and any Keychain prompt, then retry."));
        });
        const value = await request;
        if (this.closed || this.form !== form) return;
        if (op === "test") form.status = "Connection successful";
        else {
          if (op === "save") {
            this.selectedSource = value.id;
            const profiles = await this.request("profiles",{});
            this.applyProfiles(profiles,cx);
            if (form.id && !this.profile(form.id)) this.selectedSource = value.id;
            if (form.id && password) this.sourceChanged(form.id,cx);
          }
          if (op === "credentials") this.sourceChanged(form.id,cx);
          this.releaseForm();
        }
      } catch (e) { if (this.form === form) form.error = message(e); }
      finally { form.busy = false; if (!this.closed) cx.notify(); }
    });
  }

  pickPath(field,cx) {
    const form = this.form;
    cx.spawn(async cx => {
      try {
        const files = await pickFiles({prompt:field === "path" ? "Choose SQLite database" : "Choose root certificate"});
        if (this.form === form && files?.length) form.fields[field].set_value(files[0]);
      } catch (e) { if (this.form === form) form.error = message(e); }
      cx.notify();
    });
  }

  chooseFormEngine(engine,cx) {
    this.form.engine = engine;
    this.form.dialect = engine;
    cx.notify();
  }

  confirmRemove(profile,cx) {
    this.ask({title:`Remove ${profile.name}?`,body:"Only the saved data source is removed. The database is not deleted. Its consoles will disconnect and keep their SQL.",actions:[
      ["Remove",async cx => {
        try {
          await this.request("remove",{source:profile.id});
          this.applyProfiles(this.profiles.filter(p => p.id !== profile.id),cx);
          this.refreshProfiles(cx);
        } catch (e) { this.notice = message(e); }
        cx.notify();
      }],
    ]},cx);
  }

  ask(prompt,cx) {
    this.prompt?.field?.release();
    this.prompt = prompt;
    this.completion = null;
    cx.notify();
  }

  runPrompt(action,cx) {
    const prompt = this.prompt;
    const value = prompt?.field?.value();
    this.prompt = null;
    if (prompt?.field) prompt.field.release();
    cx.notify();
    if (action) cx.spawn(async cx => action(cx,value));
  }

  newConsole(source,cx,{text="",name=null,draftId=null,savedText=text} = {}) {
    if (this.prompt || this.form) return;
    const profile = this.profile(source);
    if (!profile) return;
    const id = `console-${++this.serial}`, t = theme();
    const editor = EditorState.new({language:"sql",value:text,line_numbers:true,folding:false,font_family:settings().font_family,syntax:{keyword:t.ansi5,string:t.ansi2,comment:t.muted,number:t.ansi3,type:t.ansi6,operator:t.foreground}});
    const tab = {id,kind:"console",source,sourceName:profile.name,name:name || `Console ${this.serial}`,draftId,savedText,editor,dialect:profile.dialect,engine:profile.engine,editorHandle:cx.focus_handle(),revision:0,state:"disconnected",needsReconnect:false,settingsChanged:false,results:[],activeResult:0,selectedRow:null,running:false,run:null,notice:"",fraction:1/3};
    editor.on("change",(_event,cx) => {
      tab.revision++;
      if (this.completion?.tab === tab) this.completion = null;
      cx.notify();
    });
    editor.on("focus",(_event,cx) => this.refreshProfiles(cx));
    this.tabs.push(tab);
    this.setActive(tab,cx);
    editor.focus();
  }

  setActive(tab,cx) {
    this.active = tab?.id || null;
    this.completion = null;
    cx.notify();
  }

  openFile(source,cx) {
    cx.spawn(async cx => {
      try {
        const files = await pickFiles({prompt:"Open SQL file"});
        if (!files?.length) return;
        const text = await readTextFile(files[0]);
        if (text == null) throw new Error("SQL file no longer exists.");
        if (this.closed || !this.profile(source)) return;
        this.newConsole(source,cx,{text,name:files[0].split(/[\\/]/).pop(),savedText:""});
      } catch (e) { this.notice = message(e); cx.notify(); }
    });
  }

  openDraft(source,draft,cx) {
    const tab = this.tabs.find(t => t.source === source && t.draftId === draft.id);
    if (tab) { this.setActive(tab,cx); tab.editor.focus(); }
    else this.newConsole(source,cx,{text:draft.text,name:draft.name,draftId:draft.id});
  }

  saveDraft(tab,cx,after = null) {
    if (tab.saving) return;
    if (!this.profile(tab.source)) { tab.notice = "The data source has been removed. Copy the SQL before closing."; cx.notify(); return; }
    const field = InputState.new({value:tab.name});
    this.ask({title:"Save SQL draft",body:"Drafts are stored on this desktop and may contain sensitive SQL literals.",field,actions:[
      ["Save",async (cx,value) => {
        const name = value?.trim();
        if (!name) { tab.notice = "Enter a draft name."; cx.notify(); return; }
        const text = tab.editor.value();
        tab.saving = true;
        cx.notify();
        try {
          const draft = await this.request("saveDraft",{source:tab.source,id:tab.draftId || undefined,name,text});
          tab.draftId = draft.id;
          tab.name = draft.name;
          tab.savedText = text;
          this.cache.delete(key("drafts",tab.source,undefined,undefined));
          if (this.expanded.has(key("drafts",tab.source))) this.fetchBranch("drafts",tab.source,undefined,undefined,cx);
          if (after) await after(cx);
        } catch (e) { tab.notice = message(e); }
        finally { tab.saving = false; cx.notify(); }
      }]
    ]},cx);
  }

  closeTab(tab,cx) {
    if (tab.kind !== "console") { this.removeTab(tab,cx); return; }
    const close = cx => {
      if (isTransaction(tab) || tab.running) this.ask({title:`Disconnect ${tab.name}?`,body:"Closing interrupts any running SQL and rolls back any open transaction.",actions:[["Disconnect and close",cx => this.removeTab(tab,cx)]]},cx);
      else this.removeTab(tab,cx);
    };
    if (tab.editor.value() !== tab.savedText) {
      const actions = [];
      if (this.profile(tab.source)) actions.push(["Save",cx => this.saveDraft(tab,cx,close)]);
      actions.push(["Discard",close]);
      this.ask({title:`Close ${tab.name}?`,body:"This console has unsaved SQL.",actions},cx);
    } else close(cx);
  }

  removeTab(tab,cx) {
    const index = this.tabs.indexOf(tab);
    if (index < 0) return;
    this.tabs.splice(index,1);
    this.drag = null;
    if (tab.kind === "console") {
      tab.run = null;
      tab.editor.release();
      tab.editorHandle.release();
      cx.spawn(async cx => {
        try { await this.request("disconnect",{console:tab.id}); }
        catch(e) { this.notice = message(e); }
        cx.notify();
      });
    }
    if (this.active === tab.id) this.setActive(this.tabs[Math.min(index,this.tabs.length-1)],cx);
    cx.notify();
  }

  reconnect(tab,cx) {
    if (!this.profile(tab.source)) return;
    const action = async cx => {
      tab.run = null;
      tab.running = false;
      tab.state = "disconnected";
      tab.needsReconnect = true;
      cx.notify();
      try {
        if (this.client.closed) {
          this.connectClient(cx);
          const profiles = await this.request("profiles",{});
          this.applyProfiles(profiles,cx);
          for (const profile of profiles) this.refreshSource(profile.id,cx);
          this.notice = "";
        } else await this.request("disconnect",{console:tab.id});
        const p = this.profile(tab.source);
        if (p) {
          tab.engine = p.engine;
          if (tab.dialect !== "ansi") tab.dialect = p.engine;
          tab.settingsChanged = false;
          tab.needsReconnect = false;
          tab.notice = "Ready. The next Run opens a new session.";
        }
      } catch(e) { tab.notice = message(e); }
      cx.notify();
    };
    if (isTransaction(tab) || tab.running) this.ask({title:`Reconnect ${tab.name}?`,body:"This interrupts running SQL and rolls back the open transaction.",actions:[["Reconnect",action]]},cx);
    else cx.spawn(action);
  }

  runSql(tab,script,cx) {
    if (tab.running || tab.needsReconnect || (tab.settingsChanged && tab.state === "disconnected") || !this.profile(tab.source)) return;
    const text = tab.editor.value(), {start,end} = rangeOf(tab.editor);
    const mode = script ? "script" : start !== end ? "selection" : "caret";
    const sql = mode === "selection" ? text.slice(start,end) : text;
    if (!sql.trim()) { tab.notice = "No SQL to run."; cx.notify(); return; }
    const caret = mode === "selection" ? 0 : Array.from(text.slice(0,start)).length;
    this.completion = null;
    tab.notice = "";
    tab.results = [];
    tab.activeResult = 0;
    tab.selectedRow = null;
    tab.running = true;
    const previous = tab.state;
    tab.state = "running";
    cx.notify();
    cx.spawn(async cx => {
      let request;
      try {
        request = this.request("run",{source:tab.source,console:tab.id,sql,mode,caret},result => {
          if (tab.run !== request?.id || !tab.running) return;
          tab.results.push(result);
          if (result.error) { tab.activeResult = tab.results.length-1; tab.selectedRow = null; }
          cx.notify();
        });
        tab.run = request.id;
        const value = await request;
        if (tab.run !== request.id || !tab.running) return;
        tab.state = value.state;
        if (value.state === "disconnected") tab.needsReconnect = true;
        if (!tab.results.length) tab.notice = "No statement executed.";
      } catch(e) {
        if (!tab.running || (request && tab.run !== request.id)) return;
        tab.notice = message(e);
        tab.state = previous;
      } finally {
        if (tab.running && (!request || tab.run === request.id)) {
          tab.running = false;
          tab.run = null;
          cx.notify();
        }
      }
    });
  }

  cancelRun(tab,cx) {
    if (!tab.running || tab.run == null) return;
    const run = tab.run;
    cx.spawn(async cx => {
      try { await this.request("cancel",{console:tab.id,run}); }
      catch(e) { if (tab.run === run) tab.notice = message(e); }
      cx.notify();
    });
  }

  openObject(source,schema,relation,cx) {
    this.selectedSource = source;
    this.selectedObject = key(source,schema,relation.name);
    let tab = this.tabs.find(t => t.kind === "object" && t.source === source && t.schema === schema && t.name === relation.name);
    if (!tab) {
      tab = {id:`object-${++this.serial}`,kind:"object",name:relation.name,schema,source,relationKind:relation.kind,section:"Columns",results:[],activeResult:0,selectedRow:null,running:false,previewError:""};
      this.tabs.push(tab);
    }
    this.setActive(tab,cx);
    this.fetchBranch("describe",source,schema,relation.name,cx);
  }

  preview(tab,cx) {
    if (tab.running || !this.profile(tab.source)) return;
    const generation = this.generation(tab.source);
    tab.running = true;
    tab.section = "Data";
    tab.results = [];
    tab.activeResult = 0;
    tab.selectedRow = null;
    tab.previewError = "";
    cx.notify();
    cx.spawn(async cx => {
      try {
        const result = await this.request("preview",{source:tab.source,schema:tab.schema,name:tab.name});
        if (generation === this.generation(tab.source)) tab.results = [result];
      } catch(e) { if (generation === this.generation(tab.source)) tab.previewError = message(e); }
      finally { tab.running = false; cx.notify(); }
    });
  }

  validCompletion(snapshot) {
    if (this.completion !== snapshot || this.active !== snapshot.tab.id || snapshot.tab.revision !== snapshot.revision || this.generation(snapshot.tab.source) !== snapshot.generation || !this.profile(snapshot.tab.source)) return false;
    const range = rangeOf(snapshot.tab.editor);
    return snapshot.text === snapshot.tab.editor.value() && range.start === snapshot.caret && range.end === snapshot.caret && snapshot.dialect === snapshot.tab.dialect;
  }

  completeSql(tab,cx) {
    if (!this.profile(tab.source) || tab.settingsChanged) return;
    const range = rangeOf(tab.editor);
    if (range.start !== range.end) { tab.notice = "Place the caret inside an identifier to complete it."; cx.notify(); return; }
    const snapshot = {tab,revision:tab.revision,generation:this.generation(tab.source),text:tab.editor.value(),caret:range.start,dialect:tab.dialect,loading:true,items:[],selected:0,error:""};
    this.completion = snapshot;
    cx.notify();
    cx.spawn(async cx => {
      try {
        const items = await complete({text:snapshot.text,caret:snapshot.caret,engine:tab.engine,dialect:snapshot.dialect,
          schemas:() => this.load("schemas",tab.source,undefined,undefined,cx,true),
          objects:schema => this.load("objects",tab.source,schema,undefined,cx,true),
          describe:(schema,name) => this.load("describe",tab.source,schema,name,cx,true)});
        if (!this.validCompletion(snapshot)) { if (this.completion === snapshot) this.completion = null; return; }
        snapshot.items = items;
        if (items.length) this.suggestionHandle.focus();
      } catch(e) { if (this.completion === snapshot) snapshot.error = message(e); }
      finally { snapshot.loading = false; cx.notify(); }
    });
  }

  dismissCompletion(cx) {
    const tab = this.completion?.tab;
    this.completion = null;
    if (tab && this.active === tab.id) tab.editor.focus();
    cx.notify();
  }

  acceptCompletion(index,cx) {
    const s = this.completion;
    if (!s || !this.validCompletion(s)) { this.dismissCompletion(cx); return; }
    const item = s.items[index];
    if (item) {
      this.completion = null;
      s.tab.editor.set_selected_range({start:item.start,end:item.end});
      s.tab.editor.replace(item.insert);
      s.tab.editor.focus();
      cx.notify();
    }
  }

  editorKey(tab,event,cx) {
    if (this.active !== tab.id || this.form || this.prompt) return;
    const chord = event.keystroke;
    if (chord === (window()?.platform === "macos" ? "cmd-enter" : "ctrl-enter")) {
      cx.stop_propagation(); this.runSql(tab,false,cx);
    } else if (chord === "ctrl-space") {
      cx.stop_propagation(); this.completeSql(tab,cx);
    } else if (event.key === "escape" && this.completion) {
      cx.stop_propagation(); this.dismissCompletion(cx);
    }
  }

  branchRows(op,source,schema,indent,render) {
    const entry = this.cached(op,source,schema,undefined), id = key(op,source,schema);
    if (!entry || entry.loading) return [div().pl(18+indent*13).py(4).child(label("Loading…"))];
    if (entry.error) return [v_flex().p(6).gap(3).child(label(entry.error,theme().ansi1)).child(button(`${id}-retry`,"Retry",cx => this.fetchBranch(op,source,schema,undefined,cx)))];
    if (!entry.value?.length) return [div().pl(18+indent*13).py(4).child(label(op === "drafts" ? "No saved drafts" : "Empty"))];
    return entry.value.flatMap(render);
  }

  explorer() {
    const t = theme(), selected = this.profile(this.selectedSource);
    const tree = v_flex().p(5).gap(1);
    for (const p of this.profiles) {
      const expanded = this.expanded.has(key("schemas",p.id));
      tree.children([treeRow(key("source",p.id),0,expanded ? "▾" : "▸",p.name,engineName(p.engine),this.selectedSource===p.id&&!this.selectedObject,cx => this.toggleBranch("schemas",p.id,undefined,cx))]);
      if (!expanded) continue;
      tree.children(this.branchRows("schemas",p.id,undefined,1,row => {
        const schema = schemaName(row), open = this.expanded.has(key("objects",p.id,schema));
        const rows = [treeRow(key("schema",p.id,schema),1,open?"▾":"▸",schema,"",false,cx => this.toggleBranch("objects",p.id,schema,cx))];
        if (open) rows.push(...this.branchRows("objects",p.id,schema,2,object => [treeRow(key("relation",p.id,schema,object.name),2,"▪",object.name,object.kind,this.selectedObject === key(p.id,schema,object.name),cx => this.openObject(p.id,schema,object,cx))]));
        return rows;
      }));
      const draftsOpen = this.expanded.has(key("drafts",p.id));
      tree.child(treeRow(key("drafts-node",p.id),1,draftsOpen?"▾":"▸","Saved drafts","",false,cx => this.toggleBranch("drafts",p.id,undefined,cx)));
      if (draftsOpen) tree.children(this.branchRows("drafts",p.id,undefined,2,draft => [treeRow(key("draft",p.id,draft.id),2,"▪",draft.name,"",false,cx => this.openDraft(p.id,draft,cx))]));
    }
    return v_flex().w(252).h_full().flex_none().min_h(0).bg(t.chrome).border_r(1).border_color(t.border)
      .child(bar().child(div().font_semibold().child("Database Explorer")).child(div().flex_1()).child(button("add-source-small","+",cx => this.showForm(null,cx))))
      .when(this.profilesLoading, e => e.child(div().p(8).child(label("Loading data sources…"))))
      .when(Boolean(this.profilesError),e => e.child(v_flex().p(8).gap(5).child(label(this.profilesError,t.ansi1)).child(button("retry-profiles","Retry",cx => this.client?.closed ? this.restartClient(cx) : this.refreshProfiles(cx)))))
      .child(scroll("database-tree",tree))
      .child(v_flex().flex_none().p(8).gap(5).border_t(1).border_color(t.border)
        .child(button("add-source","Add data source",cx => this.showForm(null,cx),{primary:!selected}))
        .when(Boolean(selected),e => e.children([
          h_flex().gap(5).child(button("new-console","New console",cx => this.newConsole(selected.id,cx),{primary:true})).child(button("open-file","Open SQL file",cx => this.openFile(selected.id,cx))),
          h_flex().gap(5).child(button("refresh-source","Refresh",cx => this.refreshSource(selected.id,cx))).child(button("edit-source","Edit",cx => this.showForm(selected,cx))).child(button("remove-source","Remove",cx => this.confirmRemove(selected,cx))),
          h_flex().gap(5).child(button("test-source","Test connection",cx => this.showForm(selected,cx))).when(selected.engine === "postgresql",row => row.child(button("source-password","Password",cx => this.showForm(selected,cx,true))))
        ])));
  }

  formView() {
    const form = this.form, t = theme(), f = form.fields;
    const body = v_flex().w_full().max_w(540).gap(12).p(18)
      .child(div().text_size(19).font_semibold().child(form.credentialsOnly ? `Password for ${form.sourceName}` : form.id ? "Edit data source" : "Add data source"));
    if (!form.credentialsOnly) body.child(input(f.name,"Name"))
      .child(v_flex().gap(5).child(label("Engine")).child(h_flex().gap(5).children(["sqlite","postgresql"].map(engine => button(`engine-${engine}`,engineName(engine),cx => this.chooseFormEngine(engine,cx),{selected:form.engine===engine,disabled:form.busy})))));
    if (!form.credentialsOnly && form.engine === "sqlite") body.child(input(f.path,"Database path on this desktop",button("pick-database","Browse…",cx => this.pickPath("path",cx),{disabled:form.busy})));
    if (form.engine === "postgresql") {
      if (!form.credentialsOnly) body.child(input(f.host,"Host (connected from this desktop)")).child(input(f.port,"Port")).child(input(f.database,"Database")).child(input(f.user,"User"));
      body.child(input(f.password,form.credentialsOnly ? "Password (blank clears saved password)" : form.id ? "Password (blank keeps saved password for unchanged connection)" : "Password (blank uses libpq password file)"))
        .child(label("Passwords are saved in the desktop credential store, not the profile catalog."));
      if (!form.credentialsOnly) body.child(v_flex().gap(5).child(label("SSL mode")).child(h_flex().gap(4).children(["verify-full","verify-ca","require","disable"].map(mode => button(`ssl-${mode}`,mode,cx => {form.sslmode=mode;cx.notify();},{selected:form.sslmode===mode,disabled:form.busy})))))
        .child(input(f.sslrootcert,"Root certificate (optional)",button("pick-ca","Browse…",cx => this.pickPath("sslrootcert",cx),{disabled:form.busy})));
    }
    if (!form.credentialsOnly) body.child(v_flex().gap(4).child(label("Editor dialect")).child(h_flex().gap(5).children([form.engine,"ansi"].map(dialect => button(`dialect-${dialect}`,dialectName(dialect),cx=>{form.dialect=dialect;cx.notify();},{selected:form.dialect===dialect,disabled:form.busy})))));
    return scroll("source-form",body.when(Boolean(form.error),e => e.child(div().text_color(t.ansi1).child(form.error)))
      .when(Boolean(form.status),e => e.child(div().text_color(t.ansi2).child(form.status)))
      .child(h_flex().gap(6).child(button("form-save",form.busy&&form.busy!=="test"?"Saving…":form.credentialsOnly?"Set password":"Save",cx => this.submitForm(form.credentialsOnly?"credentials":"save",cx),{primary:true,disabled:form.busy}))
        .when(!form.credentialsOnly,e=>e.child(button("form-test",form.busy==="test"?"Testing connection…":"Test connection",cx => this.submitForm("test",cx),{disabled:form.busy})))
        .child(button("form-cancel","Cancel",cx=>{this.releaseForm();cx.notify();},{disabled:form.busy}))));
  }

  promptView() {
    const p = this.prompt;
    return v_flex().p(18).gap(12).child(div().text_size(18).font_semibold().child(p.title)).child(div().text_color(theme().muted).child(p.body))
      .when(Boolean(p.field),e=>e.child(input(p.field,"Draft name")))
      .child(h_flex().gap(6).children(p.actions.map(([text,action],i)=>button(`prompt-${i}`,text,cx=>this.runPrompt(action,cx),{primary:i===0}))).child(button("prompt-cancel","Cancel",cx=>this.runPrompt(null,cx))));
  }

  tabBar() {
    const t=theme();
    return div().id("sql-tabs-scroll").w_full().h(34).flex_none().overflow_x_scroll()
      .child(h_flex().h_full().gap(2).items_center().bg(t.chrome).border_b(1).border_color(t.border)
        .children(this.tabs.map(tab=>h_flex().id(`tab-${tab.id}`).h_full().gap(5).px(8).items_center().flex_none().cursor_pointer()
          .bg(this.active===tab.id?t.surface:t.chrome).hover(s=>s.bg(t.hover)).on_click((_event,cx)=>{this.setActive(tab,cx);if(tab.editor) tab.editor.focus();})
          .child(div().text_color(this.active===tab.id?t.accent:t.muted).child(tab.kind==="console"?">_":"▦"))
          .child(div().max_w(200).truncate().child(tab.name+(tab.editor&&tab.editor.value()!==tab.savedText?" *":"")))
          .child(button(`close-${tab.id}`,"×",cx=>this.closeTab(tab,cx),{disabled:tab.saving})))));
  }

  suggestions() {
    const s = this.completion, t = theme();
    if (!s) return null;
    const height = s.loading || !s.items.length ? 34 : Math.min(s.items.length,6)*25+10;
    return v_flex().id("sql-suggestions").h(height).flex_none().w_full().border_b(1).border_color(t.accent).bg(t.popover)
      .track_focus(this.suggestionHandle).on_key_down((event,cx)=>{
        if (event.key === "escape") this.dismissCompletion(cx);
        else if (event.key === "enter") this.acceptCompletion(s.selected,cx);
        else if (event.key === "up" || event.key === "down") {
          s.selected = Math.max(0,Math.min(s.items.length-1,s.selected+(event.key==="up"?-1:1)));
          this.suggestionScroll.scroll_to_item(s.selected); cx.notify();
        } else return;
        cx.stop_propagation();
      }).child(s.loading || !s.items.length ? h_flex().p(5).gap(5).child(div().flex_1().child(label(s.loading?"Loading suggestions…":s.error||"No suggestions"))).child(button("dismiss-suggestions","×",cx=>this.dismissCompletion(cx))) :
        div().id("suggestions-list").size_full().overflow_y_scroll().track_scroll(this.suggestionScroll).children(s.items.map((item,i)=>h_flex().id(`suggest-${i}`).h(25).w_full().gap(8).px(8).items_center().cursor_pointer()
          .bg(s.selected===i?t.selected:t.popover).hover(st=>st.bg(t.hover)).on_click((_e,cx)=>this.acceptCompletion(i,cx)).child(div().font_family(settings().font_family).child(item.label)).child(div().min_w(0).truncate().child(label(item.detail||""))))));
  }

  consoleView(tab) {
    const t = theme(), p = this.profile(tab.source), disabled = !p || tab.running || tab.needsReconnect || (tab.settingsChanged && tab.state === "disconnected");
    const paneHeight = Math.max(100, this.workHeight);
    const resultHeight = Math.max(35, Math.round(paneHeight * tab.fraction));
    const statusColor = tab.running ? t.accent : tab.state === "disconnected" ? t.muted : /failed/i.test(tab.state) ? t.ansi1 : isTransaction(tab) ? t.ansi3 : t.ansi2;
    return v_flex().flex_1().min_h(0).min_w(0)
      .child(div().id("sql-toolbar-scroll").w_full().h(36).flex_none().overflow_x_scroll().child(h_flex().flex_none().items_center().gap(6).px(8).py(5).bg(t.chrome).border_b(1).border_color(t.border)
        .child(button("run-sql","Run",cx=>this.runSql(tab,false,cx),{primary:true,disabled}))
        .child(button("run-script","Run script",cx=>this.runSql(tab,true,cx),{disabled}))
        .child(button("cancel-run","Cancel",cx=>this.cancelRun(tab,cx),{disabled:!tab.running}))
        .child(div().h(18).w(1).bg(t.border))
        .child(div().flex_none().text_color(t.foreground).font_semibold().child(p?.name || tab.sourceName))
        .child(button("dialect-toggle",dialectName(tab.dialect),cx=>{tab.dialect=tab.dialect==="ansi"?tab.engine:"ansi";this.completion=null;cx.notify();}))
        .child(button("complete-sql","Complete",cx=>this.completeSql(tab,cx),{disabled:!p||tab.settingsChanged}))
        .child(button("save-draft","Save draft",cx=>this.saveDraft(tab,cx),{disabled:!p||tab.saving}))
        .child(button("reconnect", "Reconnect",cx=>this.reconnect(tab,cx),{disabled:!p}))
        .child(label(stateLabel(tab.state),statusColor))))
      .when(!p,e=>e.child(div().p(7).text_color(t.ansi1).child("Data source removed. SQL is retained; execution is disabled.")))
      .when(Boolean(p && tab.settingsChanged),e=>e.child(div().p(7).text_color(t.ansi3).child("Connection settings changed. Reconnect to apply them to this console.")))
      .when(Boolean(tab.notice),e=>e.child(div().p(7).text_color(t.muted).child(tab.notice)))
      .when(this.completion?.tab === tab,e=>e.child(this.suggestions()))
      .child(v_flex().id("console-split").flex_1().min_h(0).min_w(0).on_size_change((size,cx)=>{
        const height=size.height/zoom();if(Math.abs(this.workHeight-height)>1){this.workHeight=height;cx.notify();}
      }).child(div().id(`editor-wrap-${tab.id}`).flex_1().min_h(0).min_w(0).track_focus(tab.editorHandle).on_key_down((event,cx)=>this.editorKey(tab,event,cx))
        .on_mouse_down("left",(_event,cx)=>{if(this.completion?.tab===tab){this.completion=null;cx.notify();}})
        .child(Editor.new(tab.editor).size_full()))
        .child(div().id("result-divider").h(7).flex_none().w_full().cursor_row_resize().bg(t.chrome).border_t(1).border_b(1).border_color(t.border).hover(s=>s.bg(t.accent))
          .on_mouse_down("left",(event,cx)=>{this.drag={tab,y:event.position.y,height:resultHeight,paneHeight};cx.stop_propagation();})
          .on_window_mouse_move((event,cx)=>{
            if (!this.drag || this.drag.tab!==tab) return;
            if (event.pressed_button !== "left") {this.drag=null;return;}
            const d=this.drag, height=d.height+(d.y-event.position.y)/zoom();
            tab.fraction=Math.max(.12,Math.min(.84,height/d.paneHeight));cx.notify();
          }).on_window_mouse_up("left",()=>{this.drag=null;}))
        .child(renderResults(tab,Math.min(resultHeight,paneHeight-22),cx=>cx.notify())));
  }

  structureRows(tab,description) {
    const t=theme();
    let headers, rows;
    if (tab.section === "Columns") {
      headers=["Name","Type","Nullable","Default"];
      rows=description.columns.map(c=>[c.name,c.type,c.nullable?"Yes":"No",c.default??""]);
    } else if (tab.section === "Keys") {
      headers=["Name","Kind","Columns","References"];
      rows=description.keys.map(k=>[k.name,k.kind,k.columns.join(", "),k.targetTable?`${k.targetSchema}.${k.targetTable} (${k.targetColumns.join(", ")})`:""]);
    } else {
      headers=["Name","Unique","Columns / expressions","Definition"];
      rows=description.indexes.map(i=>[i.name,i.unique?"Yes":"No",i.columns.join(", "),i.definition??""]);
    }
    const widths=[180,160,240,400];
    const row=(values,header=false,index=0)=>h_flex().w_full().h(27).flex_none().bg(header?t.chrome:index%2?t.raised:t.surface)
      .children(values.map((value,i)=>div().w(widths[i]).h_full().flex_none().px(6).flex().items_center().border_r(1).border_color(t.border).truncate()
        .when(header,e=>e.font_semibold().text_color(t.muted)).when(!header,e=>e.font_family(settings().font_family)).child(String(value))));
    return div().id("structure-scroll").size_full().overflow_x_scroll().child(v_flex().w(widths.reduce((a,b)=>a+b,0)).h_full().child(row(headers,true))
      .child(scroll("structure-rows",v_flex().children(rows.map((values,i)=>row(values,false,i))).when(!rows.length,e=>e.child(div().p(9).child(label("No entries")))))));
  }

  objectView(tab) {
    const p = this.profile(tab.source), entry=this.cached("describe",tab.source,tab.schema,tab.name);
    return v_flex().flex_1().min_h(0).min_w(0).child(bar().child(div().font_semibold().child(tab.name)).child(label(`${p?.name||"Removed source"} / ${tab.schema} / ${tab.relationKind}`)))
      .child(bar().children(["Columns","Keys","Indexes"].map(section=>button(`structure-${section}`,section,cx=>{tab.section=section;cx.notify();},{selected:tab.section===section})))
        .child(button("preview-data","Data preview",cx=>this.preview(tab,cx),{selected:tab.section==="Data",disabled:!p||tab.running})))
      .child(tab.section === "Data" ? v_flex().flex_1().min_h(0).when(Boolean(tab.previewError),e=>e.child(div().p(8).text_color(theme().ansi1).child(tab.previewError)))
        .child(renderResults(tab,Math.max(60,this.size.height-145),cx=>cx.notify())) : !p ? div().p(12).child("Data source removed.") : entry?.error ? v_flex().p(12).gap(8).child(div().text_color(theme().ansi1).child(entry.error)).child(button("retry-structure","Retry",cx=>this.fetchBranch("describe",tab.source,tab.schema,tab.name,cx))) : !entry?.value ? div().p(12).child(label("Loading structure…")) : this.structureRows(tab,entry.value));
  }

  render() {
    const t=theme(), tab=this.activeTab(), selected=this.profile(this.selectedSource), showExplorer=this.explorerOverride??this.size.width>=720;
    if (this.update.installing) return v_flex().size_full().bg(t.surface).p(20).gap(8)
      .child(div().font_semibold().text_color(t.foreground).child("SQL workbench update"))
      .child(label(this.update.status));
    return v_flex().id("sql-workbench").size_full().min_w(0).min_h(0).overflow_hidden().text_color(t.foreground).text_size(12).bg(t.surface)
      .track_focus(this.handle).on_size_change((size,cx)=>{
        const width=size.width/zoom(),height=size.height/zoom();
        if(Math.abs(width-this.size.width)>1||Math.abs(height-this.size.height)>1){
          if ((width>=720)!==(this.size.width>=720)) this.explorerOverride=null;
          this.size={width,height};cx.notify();
        }
      }).child(bar().child(button("toggle-db","Database",cx=>{this.explorerOverride=!showExplorer;cx.notify();},{selected:showExplorer}))
        .child(div().font_semibold().child("SQL workbench"))
        .when(Boolean(this.update.installed),e=>e.child(label(`v${this.update.installed}`)))
        .child(div().flex_1()).when(!showExplorer&&Boolean(selected),e=>e.child(button("compact-new-console","New console",cx=>this.newConsole(selected.id,cx))))
        .child(button("check-updates",this.update.checking?"Checking…":"Check for updates",cx=>this.checkUpdates(true,cx),{disabled:checking()||this.update.checking}))
        .child(button("refresh-profiles",this.client?.closed?"Reconnect helper":"Refresh sources",cx=>this.client?.closed?this.restartClient(cx):this.refreshProfiles(cx),{disabled:checking()||this.profilesLoading})))
      .when(newer(this.update.latest,this.update.installed),e=>e.child(bar()
        .child(div().flex_1().min_w(0).child(label(`Update available: ${this.update.installed} → ${this.update.latest}`,t.accent)))
        .child(button("install-update","Install update",cx=>this.confirmUpdate(cx),{primary:true}))))
      .when(Boolean(this.update.status),e=>e.child(bar().child(div().flex_1().min_w(0).child(label(this.update.status)))
        .child(button("dismiss-update-status","×",cx=>{this.update.status="";cx.notify();}))))
      .when(Boolean(this.notice),e=>e.child(h_flex().flex_none().p(6).gap(6).child(div().flex_1().child(label(this.notice,t.ansi3))).child(button("dismiss-notice","×",cx=>{this.notice="";cx.notify();}))))
      .child(h_flex().flex_1().min_h(0).min_w(0).items_stretch().when(showExplorer,e=>e.child(this.explorer()))
        .child(v_flex().flex_1().min_w(0).min_h(0).h_full().child(this.tabBar())
          .child(this.prompt ? this.promptView() : this.form ? this.formView() : tab?.kind==="console" ? this.consoleView(tab) : tab?.kind==="object" ? this.objectView(tab) :
            v_flex().flex_1().p(24).gap(12).child(div().text_size(20).font_semibold().child("SQL console"))
              .child(div().text_color(t.muted).child(selected?`Open a console for ${selected.name} or select a relation in Database Explorer.`:"Add a PostgreSQL or SQLite data source to start exploring its tables and running SQL."))
              .child(h_flex().gap(6).child(button("empty-primary",selected?"New console":"Add data source",cx=>selected?this.newConsole(selected.id,cx):this.showForm(null,cx),{primary:true}))
                .when(Boolean(selected),e=>e.child(button("empty-open-file","Open SQL file",cx=>this.openFile(selected.id,cx))))))));
  }

  close() {
    this.closed = true;
    this.client?.close();
    for(const tab of this.tabs) if(tab.editor) {tab.editor.release();tab.editorHandle.release();}
    this.releaseForm();
    this.prompt?.field?.release();
    this.handle.release();
    this.suggestionHandle.release();
  }
}
