package org.estudely.pathweft.mini

/**
 * The locked-down page document: a strict CSP and the window.pathweft wrapper are put in before
 * any of the page's own scripts. Everything the page may load is inline or data:; the WebView
 * additionally blocks every network request and navigation.
 */
object PageHtml {
    const val CSP =
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; " +
            "font-src data:; media-src 'none'; connect-src 'none'; form-action 'none'; frame-src 'none'; " +
            "base-uri 'none'"

    /**
     * Defines window.pathweft. The Java bridge object is looked up on every call (window.__pw)
     * so removing it on pause and adding it again on resume works without reloading the page.
     */
    const val BOOTSTRAP = """(function(){
if (window.pathweft) return;
var posts=[],states=[],lastState=null;
function call(n,a){try{var x=window.__pw;return x?x[n].apply(x,a):null}catch(e){return null}}
var api={
context:function(){var s=call('context',[]);try{return JSON.parse(s)||{}}catch(e){return {}}},
list:function(){var s=call('list',[]);try{var v=JSON.parse(s);return Array.isArray(v)?v:[]}catch(e){return []}},
post:function(o){try{return call('post',[JSON.stringify(o)])===true}catch(e){return false}},
onPost:function(fn){if(typeof fn==='function')posts.push(fn)},
onState:function(fn){if(typeof fn==='function'){states.push(fn);if(lastState){try{fn(lastState)}catch(e){}}}},
storage:{
get:function(k){var s=call('storageGet',[String(k)]);return s===null||s===undefined?null:String(s)},
set:function(k,v){var s=call('storageSet',[String(k),String(v)]);return s===null||s===undefined?null:String(s)}
}
};
window.pathweft=api;
window.__pwPost=function(){for(var i=0;i<posts.length;i++){try{posts[i](api.list())}catch(e){}}};
window.__pwState=function(){var s=call('state',[]);try{lastState=JSON.parse(s)}catch(e){lastState=null}for(var i=0;i<states.length;i++){try{states[i](lastState)}catch(e){}}};
})();"""

    private val headRe = Regex("(?i)<head\\b[^>]*>")
    private val htmlRe = Regex("(?i)<html\\b[^>]*>")

    /** Inserts our CSP meta and bootstrap script at the start of the page's head. */
    fun prepare(html: ByteArray): ByteArray {
        val text = String(html, Charsets.UTF_8)
        val guard = "<meta http-equiv=\"Content-Security-Policy\" content=\"$CSP\"><script>$BOOTSTRAP</script>"
        val head = headRe.find(text)
        val out = when {
            head != null -> text.substring(0, head.range.last + 1) + guard + text.substring(head.range.last + 1)
            else -> {
                val root = htmlRe.find(text)
                if (root != null) {
                    text.substring(0, root.range.last + 1) + "<head>" + guard + "</head>" + text.substring(root.range.last + 1)
                } else {
                    "<head>$guard</head>" + text
                }
            }
        }
        return out.toByteArray(Charsets.UTF_8)
    }

    /** Extracts the text of <title>…</title>, cleaned to one line; null when absent or empty. */
    fun title(html: ByteArray): String? {
        val text = String(html, Charsets.UTF_8)
        val m = Regex("(?is)<title[^>]*>(.*?)</title>").find(text) ?: return null
        val cleaned = m.groupValues[1]
            .replace(Regex("\\s+"), " ")
            .trim()
        return cleaned.takeIf { it.isNotEmpty() }?.take(80)
    }
}
