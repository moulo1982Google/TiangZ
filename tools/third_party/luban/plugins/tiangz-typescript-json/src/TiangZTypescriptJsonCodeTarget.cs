using Luban;
using Luban.CodeTarget;
using Luban.Typescript.CodeTarget;
using Scriban;

[assembly: RegisterBehaviour]

namespace Luban.TiangZ
{
    // 继承官方 typescript-json 目标，模板目录与渲染逻辑完全沿用（含 --customTemplateDir 覆盖），
    // 只把 Scriban 单模板输出上限 TemplateContext.LimitToString 从默认 1,048,576 提高到 8,388,608 字符。
    // 仍保留显式上限：超出时 Scriban 照旧截断并接 "..."，由 tools/codegen_module_game_config.mjs 的截断检查拒绝。
    // Inherits the official typescript-json target, keeping its template directory and rendering (including
    // --customTemplateDir overrides); only raises Scriban's single-template TemplateContext.LimitToString from the
    // default 1,048,576 to 8,388,608 characters. The limit stays explicit: longer output is still cut and suffixed
    // with "...", which the truncation check in tools/codegen_module_game_config.mjs rejects.
    [CodeTarget("tiangz-typescript-json")]
    public class TiangZTypescriptJsonCodeTarget : TypescriptJsonCodeTarget
    {
        public const int TemplateOutputLimit = 8_388_608;

        protected override string TemplateDir => "typescript-json";

        protected override void OnCreateTemplateContext(TemplateContext ctx)
        {
            base.OnCreateTemplateContext(ctx);
            ctx.LimitToString = TemplateOutputLimit;
        }
    }
}
