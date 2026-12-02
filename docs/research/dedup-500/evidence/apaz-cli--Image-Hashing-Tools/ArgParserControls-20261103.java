import app.argparse.*;
public class ArgParserControls {public static void main(String[] args){
 ArgParser unknown=new ArgParser(new String[]{"--unknown","folder"});if(unknown.targets().length!=1)throw new AssertionError();
 ArgParser dash=new ArgParser(new String[]{"--","-folder"});if(dash.targets().length!=0)throw new AssertionError();
 ArgParser missing=new ArgParser(new String[]{"-p","--verbose","folder"});String value=missing.switchValue(new Switch("-p","--phash"));if(!value.equals("--verbose"))throw new AssertionError();
 System.out.println("unknown_option_silently_consumed=true; dash_separator_filename_lost=true; missing_option_value_consumes_next_switch=true");
}}